use fret_core::UiTree;
use fret_core::layout::{LayoutPass, ViewportMetrics};
use fret_core::paint::{PaintCache, extract_draw_list};
use fret_core::text::{
    ImePurpose, OverflowWrap, TextEffect, TextLayoutCache, TextOverflow, VisibleCharsMode,
    WhiteSpace, WordBreak,
};
use fret_data::{
    DataStore, UiValue, parse_blueprint,
    patch::{mount_blueprint, patch_blueprint},
};
use fret_render::{
    AxisStretchMode, Color, ColorMatrix, DrawCmd, DrawList, NineSliceStyle, TextureId,
};
use smol_str::SmolStr;

#[test]
fn schema_accepts_w2b_visuals_typography_and_editor_options() {
    let module = parse_blueprint(
        r#"
        @fret(1)

        @tokens {
            editor-ink: #336699
        }
        style (.panel) {
            color-matrix: "grayscale(1) saturate(0.5) hue-rotate(90deg) sepia(0.8) brightness(1.2) contrast(1.1)"
            backdrop-saturation: 0.5
        }
        style (.label) {
            overflow-wrap: "anywhere"
            word-break: "keep-all"
            white-space: "pre-line"
            word-spacing: 2px
            font-width: 75%
            text-overflow: "middle-ellipsis"
            visible-chars: 3
            visible-ratio: 0.5
            visible-chars-mode: "before-shaping"
            text-effect: "wave(4, 0.5, 6)"
        }
        template Main {
            box {
                class: "panel"
            }
            nine_slice {
                nine-slice-x: "tile"
                nine-slice-y: "tile-fit"
                omit-center: true
                radial-fill: 0.25
                radial-start-angle: "90deg"
                radial-clockwise: false
            }
            text {
                value: "Status"
                class: "label"
            }
            text_input {
                value: "Filter"
                select-all-on-focus: true
                deselect-on-focus-loss: false
                middle-mouse-paste: true
                max-length: 12
                caret-blink-ms: null
                ime-purpose: "search"
                caret-color: $(editor-ink)
                selection-color: $(editor-ink)
                placeholder-color: $(editor-ink)
            }
        }
        "#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let analysis = module.analyze();
    assert!(analysis.errors.is_empty(), "{:?}", analysis.errors);
}

#[test]
fn invalid_w2b_literals_report_the_property_and_source_span() {
    for (tag, property, value) in [
        ("box", "filter", "\"brightness(2) unknown(1)\""),
        ("box", "filter", "\"brightness(2)contrast(1)\""),
        ("box", "filter", "\"hue-rotate(NaNdeg)\""),
        ("box", "backdrop-saturation", "-0.5"),
        ("sprite", "nine-slice-x", "\"repeat\""),
        ("sprite", "omit-center", "1"),
        ("sprite", "radial-fill", "1.1"),
        ("sprite", "radial-start-angle", "\"2px\""),
        ("sprite", "radial-clockwise", "1"),
        ("text", "overflow-wrap", "\"break-all\""),
        ("text", "word-break", "\"anywhere\""),
        ("text", "white-space", "\"collapse\""),
        ("text", "word-spacing", "\"25%\""),
        ("text", "font-width", "0"),
        ("text", "text-overflow", "1"),
        ("text", "visible-chars", "1.5"),
        ("text", "visible-ratio", "1e100"),
        ("text", "visible-chars-mode", "\"grapheme\""),
        ("text", "text-effect", "\"wave(2, NaN, 3)\""),
        ("text", "caret-color", "\"bogus\""),
        ("text_input", "max-length", "-1"),
        ("text_input", "caret-blink-ms", "4294967296"),
        ("text_input", "ime-purpose", "\"invalid\""),
    ] {
        let source = format!("@fret(1); template Main {{ {tag} {{ {property}: {value} }} }}");
        match parse_blueprint(&source).unwrap().compile(&[]) {
            Ok(module) => assert!(
                module
                    .analyze()
                    .errors
                    .iter()
                    .any(|error| error.message.contains(property) && error.span.len > 0),
                "{source}"
            ),
            Err(error) => assert!(
                error.message.contains(property) && error.span.len > 0,
                "{source}\n{error}"
            ),
        }
    }
}

#[test]
fn filter_alias_cascades_and_filter_functions_apply_left_to_right() {
    let source = parse_blueprint(
        r#"
        @fret(1)

        style (.glass) {
            filter: "sepia(1)"
        }
        template Main {
            box &glass {
                key: "glass"
                class: "glass"
                width: 40px
                height: 40px
                bg: #ffffff
                backdrop-blur: 6
                backdrop-saturation: saturation
                color-matrix: chain
            }
        }
        "#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let chain = store.key::<SmolStr>("chain");
    let saturation = store.key::<f64>("saturation");
    assert!(store.set_typed(chain, "brightness(200%) contrast(0.5)".into()));
    assert!(store.set_typed(saturation, 0.4));
    let mut mounted = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let [glass] = *tree.children(mounted.root()) else {
        panic!("expected a single glass panel");
    };
    let with_bias = |bias| {
        let mut matrix = ColorMatrix::IDENTITY;
        for row in &mut matrix.rows[..3] {
            row[4] = bias;
        }
        matrix
    };
    let expected = with_bias(0.25);
    assert_eq!(tree.color_matrix(glass), Some(&expected));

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
    assert!(list.commands().iter().any(|command| matches!(
        command,
        DrawCmd::BackdropBlur { saturation, .. } if *saturation == 0.4
    )));

    assert!(store.set_typed(chain, "brightness(NaN)".into()));
    assert!(store.set_typed(saturation, -1.0));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.color_matrix(glass), Some(&expected));
    assert_eq!(tree.backdrop_saturation(glass), 0.4);

    assert!(store.set_typed(chain, "contrast(0.5) brightness(2)".into()));
    assert!(store.set_typed(saturation, 0.0));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.color_matrix(glass), Some(&with_bias(0.5)));
    assert_eq!(tree.backdrop_saturation(glass), 0.0);

    let revised = parse_blueprint(
        r#"
        @fret(1)

        style (.glass) {
            filter: "sepia(1)"
        }
        template Main {
            box &glass {
                key: "glass"
                class: "glass"
                width: 40px
                height: 40px
                bg: #ffffff
                backdrop-blur: 6
                color-matrix: "none"
            }
        }
        "#,
    )
    .unwrap();
    patch_blueprint(&mut tree, &mut store, &mut mounted, revised).unwrap();
    assert_eq!(tree.children(mounted.root()), [glass]);
    assert_eq!(tree.color_matrix(glass), None);
    assert_eq!(tree.backdrop_saturation(glass), 1.0);
}

#[test]
fn sprite_styles_use_top_origin_and_update_groups_from_bindings() {
    let source = parse_blueprint(
        r#"
        @fret(1)

        style (nine_slice) {
            nine-slice-y: "tile-fit"
            omit-center: true
        }
        template Main {
            sprite {
                width: 32px
                height: 32px
                texture: atlas
                radial-fill: amount
                radial-start-angle: start
                radial-clockwise: clockwise
            }
            nine_slice {
                width: 32px
                height: 32px
                texture: atlas
                nine-slice: insets
                nine-slice-x: horizontal
            }
        }
        "#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let atlas = store.key::<TextureId>("atlas");
    let amount = store.key::<f64>("amount");
    let start = store.key::<SmolStr>("start");
    let clockwise = store.key::<bool>("clockwise");
    let insets = store.key::<[f32; 4]>("insets");
    let horizontal = store.key::<SmolStr>("horizontal");
    assert!(store.set_typed(atlas, TextureId(7)));
    assert!(store.set_typed(amount, 0.25));
    assert!(store.set_typed(start, "90deg".into()));
    assert!(store.set_typed(clockwise, false));
    assert!(store.set_typed(insets, [2.0; 4]));
    assert!(store.set_typed(horizontal, "tile".into()));
    let mut mounted = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let [sprite, slices] = *tree.children(mounted.root()) else {
        panic!("expected a sprite and a nine-slice");
    };
    tree.layout(LayoutPass::new(ViewportMetrics::new([100.0, 80.0])));
    let sample = |tree: &UiTree, id, point| {
        tree.sprite_point_to_uv(id, point, [32.0; 2], None)
            .is_some()
    };
    let northeast = [24.0, 8.0];
    let northwest = [8.0, 8.0];
    let southeast = [24.0, 24.0];
    assert!(sample(&tree, sprite, northeast));
    assert!(!sample(&tree, sprite, southeast));
    assert_eq!(
        tree.nine_slice_style(slices),
        NineSliceStyle {
            horizontal_stretch: AxisStretchMode::Tile,
            vertical_stretch: AxisStretchMode::TileFit,
            omit_center: true,
        }
    );
    assert!(sample(&tree, slices, [1.0, 1.0]));
    assert!(!sample(&tree, slices, [16.0, 16.0]));

    assert!(store.set_typed(clockwise, true));
    assert!(store.set_typed(horizontal, "stretch".into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(!sample(&tree, sprite, northeast));
    assert!(sample(&tree, sprite, southeast));
    assert_eq!(
        tree.nine_slice_style(slices),
        NineSliceStyle {
            horizontal_stretch: AxisStretchMode::Stretch,
            vertical_stretch: AxisStretchMode::TileFit,
            omit_center: true,
        }
    );

    assert!(store.set(start.id(), UiValue::Null));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert!(sample(&tree, sprite, northeast));
    assert!(!sample(&tree, sprite, northwest));

    assert!(store.set(amount.id(), UiValue::Null));
    mounted.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.sprite_radial_fill(sprite), None);
    assert!(sample(&tree, sprite, northwest));
}

#[test]
fn text_styles_bind_reveal_and_effect_and_resolve_lexical_editor_colors() {
    let source = parse_blueprint(
        r#"
        @fret(1)

        @tokens {
            editor-ink: #336699
        }
        theme high_contrast {
            @tokens {
                editor-ink: #ffffff
            }
        }
        style (.label) {
            overflow-wrap: "anywhere"
            word-break: "keep-all"
            white-space: "pre-line"
            word-spacing: -2px
            font-width: 75%
            text-overflow: "middle-ellipsis"
            visible-ratio: 0.5
            visible-chars-mode: "before-shaping"
        }
        style (.editor) {
            caret-color: $(editor-ink)
            selection-color: $(editor-ink)
            placeholder-color: $(editor-ink)
        }
        template Main {
            text {
                value: "Status"
                class: "label"
                visible-chars: count
                text-effect: effect
            }
            text_area {
                value: "Filter"
                class: "editor"
            }
        }
        "#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let count = store.key::<i64>("count");
    let effect = store.key::<SmolStr>("effect");
    assert!(store.set_typed(count, 4));
    assert!(store.set_typed(effect, "shake(2, 12)".into()));
    let mut mounted = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let [label, editor] = *tree.children(mounted.root()) else {
        panic!("expected a label and an editor");
    };
    let style = tree.text_style(label).unwrap();
    assert_eq!(style.overflow_wrap, OverflowWrap::Anywhere);
    assert_eq!(style.word_break, WordBreak::KeepAll);
    assert_eq!(style.white_space, WhiteSpace::PreLine);
    assert_eq!(style.word_spacing, -2.0);
    assert_eq!(style.font_width, 0.75);
    assert_eq!(style.text_overflow, TextOverflow::MiddleEllipsis);
    assert_eq!(style.visible_chars_mode, VisibleCharsMode::BeforeShaping);
    assert_eq!(style.visible_chars, Some(4));
    assert_eq!(style.visible_ratio, Some(0.5));
    assert_eq!(
        style.text_effect,
        Some(TextEffect::Shake {
            amplitude: 2.0,
            frequency: 0.0,
            speed: 12.0,
        })
    );
    let editor_colors = |tree: &UiTree| {
        let style = tree.text_style(editor).unwrap();
        [
            style.caret_color,
            style.selection_color,
            style.placeholder_color,
        ]
    };
    assert_eq!(
        editor_colors(&tree),
        [Some(Color::from_srgb8(0x33, 0x66, 0x99, 0xff)); 3]
    );
    mounted
        .set_themes(&mut tree, &mut store, ["high_contrast".into()])
        .unwrap();
    assert_eq!(editor_colors(&tree), [Some(Color::WHITE); 3]);

    assert!(store.set_typed(count, 1));
    assert!(store.set_typed(effect, "rainbow(1.5)".into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    let style = tree.text_style(label).unwrap();
    assert_eq!(style.visible_chars, Some(1));
    assert_eq!(
        style.text_effect,
        Some(TextEffect::Rainbow {
            speed: 1.5,
            frequency: 0.1,
        })
    );

    assert!(store.set(count.id(), UiValue::Null));
    assert!(store.set_typed(effect, "none".into()));
    mounted.flush(&mut tree, &mut store).unwrap();
    let style = tree.text_style(label).unwrap();
    assert_eq!(style.visible_chars, None);
    assert_eq!(style.text_effect, None);
}

#[test]
fn text_input_options_reach_retained_edit_config() {
    let source = parse_blueprint(
        r#"
        @fret(1)

        template Main {
            text_input {
                value: "Filter"
                select-all-on-focus: true
                deselect-on-focus-loss: false
                middle-mouse-paste: true
                max-length: 12
                caret-blink-ms: null
                ime-purpose: "search"
            }
            text_area {
                value: "Notes"
                primary-enter-submit: true
                clear-on-escape: true
            }
            text_input {
                value: "Amount"
                caret-blink-ms: 0
                ime-purpose: "decimal"
            }
        }
        "#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let [filter, notes, amount] = *tree.children(mounted.root()) else {
        panic!("expected three editors");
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
    let amount = config(amount);
    assert_eq!(amount.caret_blink_interval_ms, Some(0));
    assert_eq!(amount.ime_purpose, ImePurpose::Decimal);
}
