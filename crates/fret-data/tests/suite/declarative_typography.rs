use fret_core::{
    NodeKind, UiTree,
    layout::{LayoutPass, Size, ViewportMetrics},
    paint::{PaintCache, extract_draw_list},
    text::{Alignment, FontStyle, FontWeight, LineHeight, ResolvedTextStyle, TextLayoutCache},
};
use fret_data::{DataStore, parse_blueprint, patch::mount_blueprint};
use fret_render::{Color, DrawCmd, DrawList};

#[test]
fn text_style_tokens_project_inherited_metrics_and_inline_refinements() {
    let source = parse_blueprint(
        r#"@fret(1)
extern readonly contrast: Bool = "contrast"
tokens Palette {
    label: TextStyle = {
        font_size: 18px, font_style: .italic, font_numeric: .proportional,
        line_height: 1.25x, letter_spacing: -0.5px,
    }
}
theme high_contrast for Palette {
    label = {
        font_size: 24px, font_style: .normal, font_numeric: .tabular,
        line_height: 1.5x, letter_spacing: 1px,
    }
}
skin Label {
    text_style: $Palette.label
    text_align: .center
}
export component Main() {
    col(font_weight: 600) {
        col(skin: Label) @theme(apply: contrast ? high_contrast : Palette) {
            text &inherited("Inherited")
            text &refined("Refined", font_numeric: .tabular, text_align: .end)
        }
    }
}
"#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let contrast = store.path("contrast");
    assert!(store.set(contrast, false.into()));
    let mut mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let [inherited, refined] = ["inherited", "refined"].map(|name| mount.named_node(name).unwrap());
    let layout = |tree: &mut UiTree, font_size, slant, tabular, line_height, spacing| {
        let mut measured = [false; 2];
        let mut measure = |node, _: &NodeKind, style: ResolvedTextStyle<'_>, _, _| {
            if node == inherited || node == refined {
                let has_inline_refinement = node == refined;
                measured[usize::from(has_inline_refinement)] = true;
                assert_eq!(style.font_size, font_size);
                assert_eq!(style.font_weight, FontWeight::new(600.0));
                assert_eq!(style.font_style, slant);
                assert_eq!(style.tabular_nums, has_inline_refinement || tabular);
                assert_eq!(style.line_height, LineHeight::FontSizeRelative(line_height));
                assert_eq!(style.letter_spacing, spacing);
                assert_eq!(
                    style.alignment,
                    if has_inline_refinement {
                        Alignment::End
                    } else {
                        Alignment::Center
                    }
                );
            }
            Size {
                width: style.font_size,
                height: style.font_size,
            }
        };
        tree.layout(
            LayoutPass::new(ViewportMetrics::new([240.0, 160.0])).with_measure(&mut measure),
        );
        assert_eq!(measured, [true; 2]);
    };
    layout(&mut tree, 18.0, FontStyle::Italic, false, 1.25, -0.5);
    assert!(store.set(contrast, true.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    layout(&mut tree, 24.0, FontStyle::Normal, true, 1.5, 1.0);
}

#[test]
fn text_leaf_paints_resolve_theme_colors_and_inherit_foreground() {
    let source = parse_blueprint(
        r#"@fret(1)
extern readonly contrast: Bool = "contrast"
tokens Palette { ink: Color = #000000 }
theme high_contrast for Palette { ink = #ffffff }
export component Main() {
    col(color: #0000ff) @theme(apply: contrast ? high_contrast : Palette) {
        text &literal("Literal", text_shadow: { offset_x: -1.5px, offset_y: 2px, blur: 0px, color: #ff0000 },
            text_outline: { width: 1.25px, color: #00ff00 })
        text &themed("Themed", text_shadow: { offset_x: -1.5px, offset_y: 2px, blur: 0px, color: $Palette.ink },
            text_outline: { width: 1.25px, color: $Palette.ink })
    }
}
"#,
    )
    .unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let contrast = store.path("contrast");
    assert!(store.set(contrast, false.into()));
    let mut mount = mount_blueprint(&mut tree, &mut store, source, "Main", None).unwrap();
    let mut text = TextLayoutCache::new();
    assert_eq!(
        text.register_font_bytes(include_bytes!(
            "../../../../registries/fret-ui-app/fonts/InterVariable.ttf"
        )),
        1
    );
    let mut paint = PaintCache::new();
    let mut list = DrawList::new();
    let root = mount.root();
    let mut glyph_passes = |tree: &mut UiTree| {
        tree.layout(
            LayoutPass::new(ViewportMetrics::new([240.0, 160.0])).with_text(&mut text, 1.0),
        );
        extract_draw_list(tree, root, &mut text, &mut paint, 1.0, &mut list);
        list.commands()
            .iter()
            .filter_map(|cmd| match cmd {
                DrawCmd::GlyphRun {
                    color,
                    offset,
                    stroke_width,
                    ..
                } => Some((*offset, *stroke_width, *color)),
                _ => None,
            })
            .collect::<Vec<_>>()
    };
    let red = Color::from_srgb8(255, 0, 0, 255);
    let green = Color::from_srgb8(0, 255, 0, 255);
    let blue = Color::from_srgb8(0, 0, 255, 255);
    let expected = |themed| {
        [
            ([-1.5, 2.0], 0.0, red),
            ([0.0; 2], 1.25, green),
            ([0.0; 2], 0.0, blue),
            ([-1.5, 2.0], 0.0, themed),
            ([0.0; 2], 1.25, themed),
            ([0.0; 2], 0.0, blue),
        ]
    };
    assert_eq!(glyph_passes(&mut tree), expected(Color::BLACK));
    assert!(store.set(contrast, true.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(glyph_passes(&mut tree), expected(Color::WHITE));
}

#[test]
fn malformed_typography_literals_fail_compilation_inline_and_in_skins() {
    for (name, value) in [
        ("font_size", "true"),
        ("line_height", "false"),
        ("max_lines", "0"),
        ("letter_spacing", "true"),
        (
            "text_shadow",
            "{ offset_x: true, offset_y: 2px, blur: 0px, color: #ffffff }",
        ),
        ("text_outline", "{ width: false, color: #ffffff }"),
    ] {
        for source in [
            format!("@fret(1)\nexport component Main() {{ text(\"Label\", {name}: {value}) }}"),
            format!(
                "@fret(1)\nskin Label {{ {name}: {value} }}\nexport component Main() {{ text(\"Label\", skin: Label) }}"
            ),
        ] {
            let error = parse_blueprint(&source).unwrap_err();
            assert!(error.span.len > 0, "{source}\n{error}");
            assert!(error.message.starts_with("E205:"), "{source}\n{error}");
        }
    }
}
