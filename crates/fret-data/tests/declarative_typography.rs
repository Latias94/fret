use fret_core::{
    UiTree,
    text::{FontStyle, TextBoxTrim, TextDecorationLine},
};
use fret_data::{DataStore, parse_blueprint, patch::MountOptions};
use fret_render::Color;

#[test]
fn authored_typography_reaches_text_style_and_resolves_theme_colors() {
    let module = parse_blueprint(
        r#"
@fret(1)

@tokens {
    ink: #000000
}
theme contrast {
    @tokens {
        ink: #ffffff
    }
}
style (.label) {
    text-box-trim: "cap-baseline"
    text-shadow-offset-x: -1.5px
    text-shadow-offset-y: 2
    text-stroke-width: 1.25
    text-decoration: "underline line-through overline"
    text-decoration-thickness: 1.5
    text-underline-offset: -2
}
style (.themed) {
    text-shadow-color: $(ink)
    text-decoration-color: $(ink)
}
template Main {
    text {
        value: "Literal"
        class: "label"
        font-style: "oblique 12deg"
        font-features: "liga, kern, liga=0"
        font-variations: "wght 400, wdth 95, wght 520.5"
        font-variant-numeric: "tabular"
        text-shadow-color: #ff0000
        text-stroke-color: #00ff00
        text-decoration-color: #0000ff
    }
    text {
        value: "Themed"
        class: "label themed"
        text-stroke-color: $(ink)
    }
}
        "#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let analysis = module.analyze();
    assert!(analysis.errors.is_empty(), "{:?}", analysis.errors);

    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut mount = module
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let [literal, themed]: [_; 2] = tree.children(mount.root()).try_into().unwrap();
    let style = tree.text_style(literal).unwrap();
    assert_eq!(style.text_box_trim, TextBoxTrim::CapBaseline);
    assert_eq!(style.font_style, FontStyle::Oblique(Some(12.0)));
    assert_eq!(
        style.font_features.as_slice(),
        &[(*b"liga", 0), (*b"kern", 1)]
    );
    assert_eq!(
        style.font_variations.as_slice(),
        &[(*b"wght", 520.5), (*b"wdth", 95.0)]
    );
    assert!(style.tabular_nums);
    assert_eq!(style.shadow.unwrap().offset, [-1.5, 2.0]);
    assert_eq!(style.stroke.unwrap().width, 1.25);
    assert_eq!(style.decoration.line, TextDecorationLine::all());
    assert_eq!(style.decoration.thickness, Some(1.5));
    assert_eq!(style.decoration.offset, Some(-2.0));

    let colors = |tree: &UiTree, node| {
        let style = tree.text_style(node).unwrap();
        [
            style.shadow.unwrap().color,
            style.stroke.unwrap().color,
            style.decoration.color.unwrap(),
        ]
    };
    let literal_colors = [
        Color::from_srgb8(255, 0, 0, 255),
        Color::from_srgb8(0, 255, 0, 255),
        Color::from_srgb8(0, 0, 255, 255),
    ];
    assert_eq!(colors(&tree, literal), literal_colors);
    assert_eq!(colors(&tree, themed), [Color::BLACK; 3]);
    mount
        .set_themes(&mut tree, &mut store, ["contrast".into()])
        .unwrap();
    assert_eq!(colors(&tree, themed), [Color::WHITE; 3]);
    assert_eq!(colors(&tree, literal), literal_colors);
}

#[test]
fn malformed_typography_literals_fail_analysis_and_mount() {
    for (name, value) in [
        ("text-box-trim", r#""middle""#),
        ("text-shadow-offset-x", "true"),
        ("text-shadow-offset-y", "1e100"),
        ("text-shadow-color", r#""bogus""#),
        ("text-stroke-width", "-1"),
        ("text-stroke-color", "false"),
        ("text-decoration", "\"underline blink\""),
        ("text-decoration", "\"none overline\""),
        ("text-decoration-color", r#""bogus""#),
        ("text-decoration-thickness", "-1"),
        ("text-underline-offset", "\"50%\""),
        ("font-style", "\"oblique 12\""),
        ("font-style", "\"oblique NaNdeg\""),
        ("font-features", "\"abc=1\""),
        ("font-features", "\"liga=65536\""),
        ("font-features", "\"liga,\""),
        ("font-variations", "\"wgh 500\""),
        ("font-variations", "\"wght\""),
        ("font-variations", "\"wght 1e100\""),
        ("font-variant-numeric", r#""proportional""#),
    ] {
        for source in [
            format!(
                r#"@fret(1)
template Main {{ text {{ value: "Label"; {name}: {value} }} }}"#
            ),
            format!(
                r#"
@fret(1)

style (.label) {{
    {name}: {value}
}}
template Main {{
    text {{
        value: "Label"
        class: "label"
    }}
}}
"#
            ),
        ] {
            let module = parse_blueprint(&source).unwrap().compile(&[]).unwrap();
            let errors = module.analyze().errors;
            assert!(
                errors.iter().any(|error| {
                    error.message.contains("invalid value")
                        && error.message.contains(&format!("property `{name}`"))
                }),
                "{source}\n{errors:?}"
            );
            let error = module
                .mount(
                    &mut UiTree::new(),
                    &mut DataStore::new(),
                    "Main",
                    MountOptions::default(),
                )
                .unwrap_err();
            assert!(
                error
                    .to_string()
                    .contains(&format!("invalid `{name}` value")),
                "{source}\n{error}"
            );
        }
    }
}
