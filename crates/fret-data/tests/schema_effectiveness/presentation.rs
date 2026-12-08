use fret_core::{
    CursorIcon, FocusMode, PointerFilter,
    layout::{
        AlignContent, AlignItems, AlignSelf, Display, EdgeInsets, FlexDirection, FlexWrap,
        GridAutoFlow, GridMax, GridMin, GridPlacement, GridTrack, JustifyContent, JustifyItems,
        JustifySelf, LayoutDirection, Length, Line, Overflow, OverflowAnchor, OverscrollBehavior,
        Position, ScrollMode, TrackSize,
    },
    text::{
        Alignment, FontFeatureSettings, FontStyle, FontVariationSettings, FontWeight, LineHeight,
        OverflowWrap, TextBoxTrim, TextDecorationLine, TextDirection, TextEffect, TextOverflow,
        TextVerticalAlign, VisibleCharsMode, WhiteSpace, WordBreak,
    },
};
use fret_render::{BackgroundClip, BlendMode, BorderStyle, Color, Corners, Gradient, Isolation};

use super::super::{Coverage, Fixture};

const RED: Color = Color::from_linear(1.0, 0.0, 0.0, 1.0);

pub(crate) fn check(coverage: &mut Coverage) {
    layout_and_quad(coverage);
    edges(coverage);
    decorations(coverage);
    typography(coverage);
    compositing(coverage);
}

fn styled<'a>(
    coverage: &'a mut Coverage,
    tag: &'a str,
    attrs: &'a str,
) -> impl FnMut(&'static str, &str) -> Fixture + 'a {
    move |name, value| {
        coverage.general(&[name]);
        Fixture::styled(tag, attrs, name, value)
    }
}

fn layout_and_quad(coverage: &mut Coverage) {
    let length = Length::Px(7.0);
    let track = TrackSize {
        min: GridMin::Length(length),
        max: GridMax::Length(length),
    };
    let placement = Some(Line {
        start: GridPlacement::Span(2),
        end: GridPlacement::Auto,
    });
    observe_fields!(styled(coverage, "box", ""), |sample: &Fixture| sample.tree.style(sample.node()).unwrap();
        "width": "7" => width = length;
        "height": "7" => height = length;
        "min-width": "7" => min_width = length;
        "min-height": "7" => min_height = length;
        "max-width": "7" => max_width = length;
        "max-height": "7" => max_height = length;
        "aspect-ratio": "2" => aspect_ratio = Some(2.0);
        "display": r#""grid""# => display = Display::Grid;
        "grid-template-columns": r#""7px""# => grid_template_columns = [GridTrack::Single(track)];
        "grid-template-rows": r#""7px""# => grid_template_rows = [GridTrack::Single(track)];
        "grid-auto-columns": r#""7px""# => grid_auto_columns = [track];
        "grid-auto-rows": r#""7px""# => grid_auto_rows = [track];
        "grid-auto-flow": r#""column dense""# => grid_auto_flow = GridAutoFlow::ColumnDense;
        "grid-column": r#""span 2""# => grid_column = placement;
        "grid-row": r#""span 2""# => grid_row = placement;
        "direction": r#""rtl""# => direction = LayoutDirection::Rtl;
        "flex-direction": r#""column""# => flex_direction = FlexDirection::Column;
        "flex-wrap": r#""wrap-reverse""# => flex_wrap = FlexWrap::WrapReverse;
        "flex-basis": "7" => flex_basis = length;
        "flex-grow": "2" => flex_grow = 2.0;
        "flex-shrink": "0" => flex_shrink = 0.0;
        "align-items": r#""baseline""# => align_items = AlignItems::BASELINE;
        "align-self": r#""end""# => align_self = Some(AlignSelf::END);
        "align-content": r#""space-around""# => align_content = Some(AlignContent::SPACE_AROUND);
        "justify-content": r#""stretch""# => justify_content = JustifyContent::STRETCH;
        "justify-items": r#""start""# => justify_items = Some(JustifyItems::START);
        "justify-self": r#""end""# => justify_self = Some(JustifySelf::END);
        "gap": "7" => gap = length;
        "row-gap": "7" => row_gap = Some(length);
        "column-gap": "7" => column_gap = Some(length);
        "position": r#""absolute""# => position = Position::Absolute;
        "clip-children": "true" => clip_children = true;
        "isolate-layer": "true" => isolation = Isolation::Isolate;
        "blend-mode": r#""multiply""# => blend_mode = BlendMode::Multiply;
        "opacity": "0.25" => opacity = 0.25;
        "backdrop-blur": "7" => backdrop_blur = 7.0;
        "background": "\"#ff0000\"" => background = RED;
        "border-color": "\"#ff0000\"" => border_color = RED;
        "text-color": "\"#ff0000\"" => text_color = RED;
        "tint": "\"#ff0000\"" => tint = RED;
        "border-width": "7" => border_width = 7.0;
        "border-left-width": "7" => border_width_overrides[0] = Some(7.0);
        "border-right-width": "7" => border_width_overrides[1] = Some(7.0);
        "border-top-width": "7" => border_width_overrides[2] = Some(7.0);
        "border-bottom-width": "7" => border_width_overrides[3] = Some(7.0);
        "border-start-width": "7" => border_inline_widths[0] = Some(7.0);
        "border-end-width": "7" => border_inline_widths[1] = Some(7.0);
        "reveal-width": "0.5" => reveal_width = Some(0.5);
        "reveal-height": "0.5" => reveal_height = Some(0.5);
        "hit-slop": "7" => hit_slop = EdgeInsets::all(length);
        "z-index": "7" => z_index = 7;
        "tab-index": "7" => tab_index = Some(7);
        "autofocus": "true" => autofocus = true;
        "stop-propagation": "true" => stop_propagation = true;
        "stop-scroll": "true" => stop_scroll = true;
        "focus-mode": r#""accessibility""# => focus_mode = FocusMode::Accessibility;
        "focusable": "true" => focus_mode = FocusMode::All;
        "pointer-filter": r#""ignore-self""# => pointer_filter = PointerFilter::IgnoreSelf;
        "cursor": r#""ew-resize""# => cursor = Some(CursorIcon::EwResize);
        "scroll-mode": r#""reserve""# => scroll_mode = ScrollMode::Reserve;
        "overflow-anchor": r#""none""# => overflow_anchor = OverflowAnchor::None;
        "overscroll-behavior": r#""contain""# => overscroll_behavior = OverscrollBehavior::Contain;
        "touch-action": r#""pan-y""# => touch_action = fret_core::input::TouchAction::PanY;
    );

    coverage.general(&["mirror-rtl", "scroll-axis", "clip-path"]);
    let sample = Fixture::styled("sprite", r#"direction: "rtl""#, "mirror-rtl", "true");
    assert!(sample.tree.style(sample.node()).unwrap().mirror_rtl);
    let sample = Fixture::styled("box", "", "scroll-axis", r#""horizontal""#);
    let style = sample.tree.style(sample.node()).unwrap();
    assert_eq!(
        (style.overflow_x, style.overflow_y),
        (Overflow::Scroll, Overflow::Visible)
    );
    let mut sample = Fixture::styled(
        "box",
        "width: 40px; height: 40px",
        "clip-path",
        r#""polygon(0px 0px, 40px 0px, 0px 40px)""#,
    );
    sample.layout();
    assert_eq!(
        sample.tree.hit_test(sample.node(), [5.0, 5.0]),
        Some(sample.node())
    );
    assert_eq!(sample.tree.hit_test(sample.node(), [35.0, 35.0]), None);
}

fn edges(coverage: &mut Coverage) {
    let length = Length::Px(7.0);
    let [
        start,
        end,
        top,
        bottom,
        left,
        right,
        horizontal,
        vertical,
        all,
    ] = [
        [true, false, false, false, false, false],
        [false, true, false, false, false, false],
        [false, false, true, false, false, false],
        [false, false, false, true, false, false],
        [false, false, false, false, true, false],
        [false, false, false, false, false, true],
        [true, true, false, false, false, false],
        [false, false, true, true, false, false],
        [true, true, true, true, false, false],
    ];
    for (properties, read, default) in [
        (
            [
                "padding-start",
                "padding-end",
                "padding-top",
                "padding-bottom",
                "padding-left",
                "padding-right",
                "padding-x",
                "padding-y",
                "padding",
            ],
            (|style: fret_core::NodeStyle| style.padding) as fn(_) -> _,
            Length::Px(0.0),
        ),
        (
            [
                "margin-start",
                "margin-end",
                "margin-top",
                "margin-bottom",
                "margin-left",
                "margin-right",
                "margin-x",
                "margin-y",
                "margin",
            ],
            |style| style.margin,
            Length::Px(0.0),
        ),
        (
            [
                "inset-start",
                "inset-end",
                "inset-top",
                "inset-bottom",
                "inset-left",
                "inset-right",
                "inset-x",
                "inset-y",
                "inset",
            ],
            |style| style.inset,
            Length::Auto,
        ),
    ] {
        for (name, [start, end, top, bottom, left, right]) in properties.into_iter().zip([
            start, end, top, bottom, left, right, horizontal, vertical, all,
        ]) {
            let sample = styled(coverage, "box", "")(name, "7");
            let edge = |applies| if applies { length } else { default };
            let expected = EdgeInsets {
                start: edge(start),
                end: edge(end),
                top: edge(top),
                bottom: edge(bottom),
                left: left.then_some(length),
                right: right.then_some(length),
            };
            assert_eq!(
                read(sample.tree.style(sample.node()).unwrap()),
                expected,
                "{name}"
            );
        }
    }
    for (name, expected) in [
        ("radius", Corners::all(7.0)),
        (
            "radius-top-left",
            Corners {
                top_left: 7.0,
                ..Corners::default()
            },
        ),
        (
            "radius-top-right",
            Corners {
                top_right: 7.0,
                ..Corners::default()
            },
        ),
        (
            "radius-bottom-right",
            Corners {
                bottom_right: 7.0,
                ..Corners::default()
            },
        ),
        (
            "radius-bottom-left",
            Corners {
                bottom_left: 7.0,
                ..Corners::default()
            },
        ),
    ] {
        let sample = styled(coverage, "box", "")(name, "7");
        assert_eq!(
            sample.tree.style(sample.node()).unwrap().corners,
            expected,
            "{name}"
        );
    }
    for (name, expected) in [
        ("radius-top-start", [Some(7.0), None, None, None]),
        ("radius-top-end", [None, Some(7.0), None, None]),
        ("radius-bottom-end", [None, None, Some(7.0), None]),
        ("radius-bottom-start", [None, None, None, Some(7.0)]),
        ("radius-start", [Some(7.0), None, None, Some(7.0)]),
        ("radius-end", [None, Some(7.0), Some(7.0), None]),
    ] {
        let sample = styled(coverage, "box", "")(name, "7");
        assert_eq!(
            sample.tree.style(sample.node()).unwrap().logical_corners,
            expected,
            "{name}"
        );
    }
}

fn decorations(coverage: &mut Coverage) {
    observe_fields!(styled(coverage, "box", ""), |sample: &Fixture| sample.tree.style(sample.node()).unwrap().decoration.unwrap();
        "ring-color": "\"#ff0000\"" => ring_color = RED;
        "ring-width": "7" => ring_width = 7.0;
        "ring-offset": "7" => ring_offset = 7.0;
        "border-style": r#""dashed""# => border_style = BorderStyle::Dashed;
        "background-clip": r#""padding-box""# => background_clip = BackgroundClip::PaddingBox;
    );
    let mut sample = styled(coverage, "box", "")("shadow-offset", "offset");
    sample.set("offset", fret_data::UiValue::Vec2([2.0, 3.0]));
    let decoration = sample
        .tree
        .style(sample.node())
        .unwrap()
        .decoration
        .unwrap();
    assert_eq!(decoration.shadows[0].offset, [2.0, 3.0], "shadow-offset");
    for (name, value, inset, expected) in [
        (
            "box-shadow",
            "\"2px 3px 4px 5px #ff0000\"",
            false,
            ([2.0, 3.0], 4.0, 5.0, RED),
        ),
        (
            "shadow-offset-x",
            "7",
            false,
            ([7.0, 0.0], 0.0, 0.0, Color::BLACK.modulate_alpha(0.5)),
        ),
        (
            "shadow-offset-y",
            "7",
            false,
            ([0.0, 7.0], 0.0, 0.0, Color::BLACK.modulate_alpha(0.5)),
        ),
        (
            "shadow-blur",
            "7",
            false,
            ([0.0, 0.0], 7.0, 0.0, Color::BLACK.modulate_alpha(0.5)),
        ),
        (
            "shadow-spread",
            "7",
            false,
            ([0.0, 0.0], 0.0, 7.0, Color::BLACK.modulate_alpha(0.5)),
        ),
        (
            "shadow-color",
            "\"#ff0000\"",
            false,
            ([0.0, 0.0], 0.0, 0.0, RED),
        ),
        (
            "inset-shadow-offset-x",
            "7",
            true,
            ([7.0, 0.0], 0.0, 0.0, Color::TRANSPARENT),
        ),
        (
            "inset-shadow-offset-y",
            "7",
            true,
            ([0.0, 7.0], 0.0, 0.0, Color::TRANSPARENT),
        ),
        (
            "inset-shadow-blur",
            "7",
            true,
            ([0.0, 0.0], 7.0, 0.0, Color::TRANSPARENT),
        ),
        (
            "inset-shadow-spread",
            "7",
            true,
            ([0.0, 0.0], 0.0, 7.0, Color::TRANSPARENT),
        ),
        (
            "inset-shadow-color",
            "\"#ff0000\"",
            true,
            ([0.0, 0.0], 0.0, 0.0, RED),
        ),
    ] {
        let sample = styled(coverage, "box", "")(name, value);
        let decoration = sample
            .tree
            .style(sample.node())
            .unwrap()
            .decoration
            .unwrap_or_default();
        let [shadow] = decoration.shadows.as_slice() else {
            panic!("{name} should create one shadow")
        };
        assert_eq!(shadow.inset, inset, "{name}");
        assert_eq!(
            (shadow.offset, shadow.blur, shadow.spread, shadow.color),
            expected,
            "{name}"
        );
    }
    for (name, value, expected) in [
        (
            "gradient",
            r##""linear-gradient(0.5rad, #ff0000, #ffffff)""##,
            (0.5, [RED, Color::WHITE]),
        ),
        ("gradient-angle", "0.5", (0.5, [Color::TRANSPARENT; 2])),
        (
            "gradient-start",
            "\"#ff0000\"",
            (0.0, [RED, Color::TRANSPARENT]),
        ),
        (
            "gradient-end",
            "\"#ff0000\"",
            (0.0, [Color::TRANSPARENT, RED]),
        ),
    ] {
        let sample = styled(coverage, "box", "")(name, value);
        let style = sample.tree.style(sample.node()).unwrap();
        let Some(Gradient::Linear { angle, stops, .. }) =
            style.decoration.and_then(|decoration| decoration.gradient)
        else {
            panic!("{name} should create a linear gradient")
        };
        let [first, last] = stops.as_slice() else {
            panic!("{name} should create two gradient stops")
        };
        assert_eq!((angle, [first.color, last.color]), expected, "{name}");
    }
}

fn typography(coverage: &mut Coverage) {
    let text_style = |sample: &Fixture| sample.tree.text_style(sample.node()).unwrap().clone();
    observe_fields!(styled(coverage, "text", r#"value: "Sample""#), text_style;
        "font-size": "22" => font_size = Length::Px(22.0);
        "font-family": r#""serif""# => font_family = "serif";
        "font-weight": "650" => font_weight = FontWeight::new(650.0);
        "font-style": r#""italic""# => font_style = FontStyle::Italic;
        "font-width": "0.75" => font_width = 0.75;
        "font-features": r#""liga=0""# => font_features = FontFeatureSettings::from_slice(&[(*b"liga", 0)]);
        "font-variations": r#""wght 550""# => font_variations = FontVariationSettings::from_slice(&[(*b"wght", 550.0)]);
        "font-variant-numeric": r#""tabular""# => tabular_nums = true;
        "line-height": "22" => line_height = LineHeight::Absolute(22.0);
        "letter-spacing": "2" => letter_spacing = 2.0;
        "word-spacing": "3" => word_spacing = 3.0;
        "max-lines": "2" => max_lines = 2.try_into().ok();
        "wrap": "false" => wrap = false;
        "overflow-wrap": r#""anywhere""# => overflow_wrap = OverflowWrap::Anywhere;
        "word-break": r#""keep-all""# => word_break = WordBreak::KeepAll;
        "white-space": r#""pre-line""# => white_space = WhiteSpace::PreLine;
        "text-overflow": r#""ellipsis""# => text_overflow = TextOverflow::Ellipsis;
        "text-align": r#""center""# => alignment = Alignment::Center;
        "text-box-trim": r#""cap-baseline""# => text_box_trim = TextBoxTrim::CapBaseline;
        "text-direction": r#""rtl""# => direction = TextDirection::Rtl;
        "locale": r#""he-IL""# => locale = Some("he-IL".into());
        "visible-chars": "2" => visible_chars = Some(2);
        "visible-ratio": "0.5" => visible_ratio = Some(0.5);
        "visible-chars-mode": r#""before-shaping""# => visible_chars_mode = VisibleCharsMode::BeforeShaping;
        "text-effect": r#""shake(2, 12)""# => text_effect = Some(TextEffect::Shake { amplitude: 2.0, frequency: 0.0, speed: 12.0 });
    );
    observe_fields!(styled(coverage, "text_input", ""), text_style;
        "caret-color": "\"#ff0000\"" => caret_color = Some(RED);
        "selection-color": "\"#ff0000\"" => selection_color = Some(RED);
        "placeholder-color": "\"#ff0000\"" => placeholder_color = Some(RED);
    );
    observe_fields!(styled(coverage, "text", r#"value: "Sample""#), |sample: &Fixture| text_style(sample).decoration;
        "text-decoration": r#""underline""# => line = TextDecorationLine::UNDERLINE;
        "text-decoration-color": "\"#ff0000\"" => color = Some(RED);
        "text-decoration-thickness": "2" => thickness = Some(2.0);
        "text-underline-offset": "2" => offset = Some(2.0);
    );
    observe_fields!(styled(coverage, "text", r#"value: "Sample"; text-shadow-color: #ffffff"#), |sample: &Fixture| text_style(sample).shadow.unwrap();
        "text-shadow-offset-x": "2" => offset[0] = 2.0;
        "text-shadow-offset-y": "2" => offset[1] = 2.0;
    );
    observe_fields!(styled(coverage, "text", r#"value: "Sample""#), |sample: &Fixture| text_style(sample).shadow.unwrap();
        "text-shadow-color": "\"#ff0000\"" => color = RED;
    );
    observe_fields!(styled(coverage, "text", r#"value: "Sample""#), |sample: &Fixture| text_style(sample).stroke.unwrap();
        "text-stroke-width": "2" => width = 2.0;
        "text-stroke-color": "\"#ff0000\"" => color = RED;
    );
    let sample = styled(coverage, "text", r#"value: "Sample""#)("vertical-align", r#""bottom""#);
    assert_eq!(
        sample.tree.text_vertical_align(sample.node()),
        TextVerticalAlign::Bottom
    );
}

fn compositing(coverage: &mut Coverage) {
    observe_fields!(styled(coverage, "box", ""), |sample: &Fixture| sample.tree.transform(sample.node()).unwrap_or_default();
        "translate-x": "7" => translate[0] = 7.0;
        "translate-y": "7" => translate[1] = 7.0;
        "scale-x": "2" => scale[0] = 2.0;
        "scale-y": "2" => scale[1] = 2.0;
        "rotation": "0.25" => rotation = 0.25;
        "skew-x": "0.25" => skew[0] = 0.25;
        "skew-y": "0.25" => skew[1] = 0.25;
        "rotate-x": "0.25" => rotate_x = 0.25;
        "rotate-y": "0.25" => rotate_y = 0.25;
        "translate-z": "7" => translate_z = 7.0;
        "perspective": "200" => perspective = 200.0;
        "origin-x": "0.25" => origin[0] = 0.25;
        "origin-y": "0.25" => origin[1] = 0.25;
        "transform-origin": r#""left bottom""# => origin = [0.0, 1.0];
    );
    let sample = styled(coverage, "box", "")("filter", r#""brightness(0.5)""#);
    assert_eq!(
        sample.tree.color_matrix(sample.node()),
        Some(&fret_render::ColorMatrix::brightness(0.5))
    );
    let sample = styled(coverage, "box", "backdrop-blur: 7")("backdrop-saturation", "0.25");
    assert_eq!(sample.tree.backdrop_saturation(sample.node()), 0.25);
}
