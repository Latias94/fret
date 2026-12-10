use fret_core::{
    ActiveInputDevice, InputEvent, NavDirection, NodeKind, SeatId, UiTree,
    layout::{
        Direction, GridMax, GridMin, GridTrack, LayoutPass, Length, TrackSize, ViewportMetrics,
    },
    tree::NodeStyle,
};
use fret_data::{
    DataStore, UiValue,
    expr::{CompiledExpr, EvalScratch, PathAccessError},
    i18n::{InputPrompt, L10nRequest, LocalizedPart, Localizer},
    parse_blueprint,
    patch::{EnvironmentScope, MountOptions},
    schema::{BUILTIN_TAGS, TagDescriptor},
};
use fret_render::Color;
use smol_str::SmolStr;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
};

#[test]
fn sized_literals_preserve_numeric_values_and_track_constructors() {
    for (source, expected) in [
        ("1_000_000", UiValue::I64(1_000_000)),
        ("-9_223_372_036_854_775_808", UiValue::I64(i64::MIN)),
        ("18_446_744_073_709_551_615u64", UiValue::U64(u64::MAX)),
        ("16_384px", UiValue::Length(Length::Px(16_384.0))),
        ("1_200ms", UiValue::F64(1_200.0)),
        ("1_8e-0_1", UiValue::F64(1.8)),
        ("auto", UiValue::Length(Length::Auto)),
        ("minmax(1_024px, auto)", "minmax(1024px, auto)".into()),
        ("minmax(auto, 2fr)", "minmax(auto, 2fr)".into()),
        ("repeat(2, auto)", "repeat(2, auto)".into()),
    ] {
        let expr =
            CompiledExpr::compile_expr_with_access(source, |_| Err(PathAccessError::InvalidPath))
                .unwrap_or_else(|error| panic!("{source}: {error}"));
        assert_eq!(
            expr.try_evaluate(&[], None, &mut EvalScratch::default()),
            Ok(expected),
            "{source}"
        );
    }
    for invalid in ["100_px", "1__0", "1_.0", "1e_2", "1u6_4", "auto + 10px"] {
        assert!(
            CompiledExpr::compile_expr_with_access(invalid, |_| {
                Err(PathAccessError::InvalidPath)
            })
            .is_err(),
            "{invalid}"
        );
    }
}

#[test]
fn authored_size_reaches_node_style_and_disallows_arithmetic() {
    let source = r#"@fret(1)
template SizedBox {
    param preferred: Size = auto
    box {
        key: "typed"
        width: preferred
        height: match (preferred) { auto => 32px, _ => 48px }
    }
}
template Main {
    SizedBox
    box { key: "legacy"; width: "auto" }
}
"#;
    let mut tree = UiTree::new();
    let mount = parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(
            &mut tree,
            &mut DataStore::new(),
            "Main",
            MountOptions::default(),
        )
        .unwrap();
    let typed = tree.find_by_key(mount.root(), "typed").unwrap();
    let style = tree.style(typed).unwrap();
    assert_eq!(style.width, Length::Auto);
    assert_eq!(style.height, Length::Px(32.0));
    let legacy = tree.find_by_key(mount.root(), "legacy").unwrap();
    assert_eq!(tree.style(legacy).unwrap().width, Length::Auto);

    let arithmetic = "@fret(1)\ntemplate Main { param w: Size = 32px; box { width: w + 1px } }";
    assert!(parse_blueprint(arithmetic).unwrap().compile(&[]).is_err());
}

#[test]
fn explicit_focus_auto_uses_geometric_navigation() {
    let source = r#"@fret(1)
template Main {
    row {
        button { key: "left"; width: 24px; height: 24px }
        button {
            key: "right"
            width: 24px
            height: 24px
            @focus { left: auto; unavailable: block }
        }
    }
}
"#;
    let blueprint = parse_blueprint(source).unwrap();
    let template = blueprint.declarations("template").next().unwrap();
    let button = &template.children[0].children[1];
    assert_eq!(
        button.prop("nav-left").and_then(|entry| entry.as_str()),
        Some("auto")
    );

    let mut tree = UiTree::new();
    let mount = blueprint
        .compile(&[])
        .unwrap()
        .mount(
            &mut tree,
            &mut DataStore::new(),
            "Main",
            MountOptions::default(),
        )
        .unwrap();
    let root = mount.root();
    let left = tree.find_by_key(root, "left").unwrap();
    let right = tree.find_by_key(root, "right").unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([120.0, 80.0])));
    assert!(tree.set_focus_for_seat(root, SeatId::PRIMARY, right));
    let response = tree.dispatch(
        root,
        InputEvent::Navigate {
            direction: NavDirection::Left,
            device: ActiveInputDevice::Gamepad,
            seat: SeatId::PRIMARY,
        },
        Default::default(),
    );
    assert!(response.consumed);
    assert_eq!(tree.focused(), Some(left));
}

#[test]
fn call_instance_focus_and_class_use_the_callers_scope() {
    let source = r#"@fret(1)
extern marked: Bool
style (.hi) { bg: #ff0000 }
template Card {
    param caption: String
    param highlight: Bool = false
    button(caption) { key: "card"; width: 24px; height: 24px }
}
template Main {
    row {
        let highlight = marked
        button &outer { key: "outer"; width: 24px; height: 24px }
        button { key: "near"; width: 24px; height: 24px }
        Card(caption: "caption") {
            @focus { left: &outer; unavailable: block }
            @class(hi, highlight)
        }
    }
}
"#;
    let module = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let marked = store.path("marked");
    assert!(store.set(marked, false.into()));
    let mut mount = module
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let root = mount.root();
    let card = tree.find_by_key(root, "card").unwrap();
    let outer = tree.find_by_key(root, "outer").unwrap();
    let paint = UiValue::Color(Color::from_hex("#ff0000").unwrap());
    assert_ne!(
        mount.active_prop(&store, card, "background"),
        Some(paint.clone())
    );
    assert!(store.set(marked, true.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(mount.active_prop(&store, card, "background"), Some(paint));
    tree.layout(LayoutPass::new(ViewportMetrics::new([120.0, 80.0])));
    assert!(tree.set_focus_for_seat(root, SeatId::PRIMARY, card));
    let _ = tree.dispatch(
        root,
        InputEvent::Navigate {
            direction: NavDirection::Left,
            device: ActiveInputDevice::Gamepad,
            seat: SeatId::PRIMARY,
        },
        Default::default(),
    );
    assert_eq!(tree.focused(), Some(outer));
    let invalid = source.replace("caption: \"caption\"", "caption: \"caption\", extra: true");
    assert!(parse_blueprint(&invalid).unwrap().compile(&[]).is_err());
}

#[test]
fn authored_mixed_grid_tracks_reach_node_style() {
    let source = r#"@fret(1)
template TrackGrid {
    param tracks: List<TrackSize> = [1fr, minmax(120px, auto), auto]
    grid {
        key: "typed"
        columns: tracks
        grid-template-rows: [16px, auto]
    }
}
template Main {
    TrackGrid
    grid {
        key: "legacy"
        grid-template-columns: "1fr auto"
    }
}
"#;
    let mut tree = UiTree::new();
    let mount = parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(
            &mut tree,
            &mut DataStore::new(),
            "Main",
            MountOptions::default(),
        )
        .unwrap();
    let typed = tree.find_by_key(mount.root(), "typed").unwrap();
    let style = tree.style(typed).unwrap();
    assert_eq!(
        style.grid_template_columns,
        [
            GridTrack::fr(1.0),
            GridTrack::Single(TrackSize {
                min: GridMin::Length(Length::Px(120.0)),
                max: GridMax::Length(Length::Auto),
            }),
            GridTrack::length(Length::Auto),
        ]
    );
    assert_eq!(
        style.grid_template_rows,
        [
            GridTrack::length(Length::Px(16.0)),
            GridTrack::length(Length::Auto),
        ]
    );
    let legacy = tree.find_by_key(mount.root(), "legacy").unwrap();
    let style = tree.style(legacy).unwrap();
    assert_eq!(
        style.grid_template_columns,
        [GridTrack::fr(1.0), GridTrack::length(Length::Auto)]
    );
}

#[test]
fn typed_track_strings_admit_only_a_fraction_or_minmax() {
    let source = r#"@fret(1)
extern tracks: List<TrackSize>
template Main {
    text(f"{len(tracks)}")
}
"#;
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let path = store.path("tracks");
    let one = |text: &str| UiValue::List([UiValue::from(text)].into());
    assert!(store.set(path, one("1fr")));
    let _mount = parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    for invalid in [
        "-2fr",
        "1e40fr",
        "1fr 2fr",
        "auto",
        "repeat(2, 1fr)",
        "minmax(1fr, 2fr)",
        "minmax(-10px, 2fr)",
        "minmax(10px, repeat(2, 1fr))",
    ] {
        assert!(!store.set(path, one(invalid)), "{invalid}");
    }
    for valid in ["minmax(auto, 2fr)", "minmax(120px, auto)"] {
        assert!(store.set(path, one(valid)), "{valid}");
    }
}

#[test]
fn grid_properties_share_the_typed_boundary_for_packs_tokens_and_calc() {
    let source = r#"@fret(1)
extern flag: Bool
template GridFrame {
    forward root: Props<Layout>
    grid ...root { key: "pack" }
}
template Main {
    GridFrame() { root { columns: [100% - 12px, 1fr] } }
    grid {
        @tokens { tracks: [100% - 12px, 1fr] }
        key: "token"
        columns: $(tracks)
        width: 100% - 2px
    }
}
"#;
    let module = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let flag = store.path("flag");
    assert!(store.set(flag, false.into()));
    let mount = module
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let mut nodes = ["pack", "token"].map(|key| tree.find_by_key(mount.root(), key).unwrap());
    for node in nodes.iter_mut() {
        let style = tree.style(*node).unwrap();
        assert_eq!(style.grid_template_columns.len(), 2);
        assert!(matches!(
            style.grid_template_columns[0],
            GridTrack::Single(TrackSize {
                min: GridMin::Length(Length::Calc(_)),
                ..
            })
        ));
        assert_eq!(style.grid_template_columns[1], GridTrack::fr(1.0));
    }
    assert!(matches!(
        tree.style(nodes[1]).unwrap().width,
        Length::Calc(_)
    ));
    for columns in [
        "flag",
        "[minmax(flag, 1fr)]",
        "[minmax(1fr, 2fr)]",
        "[minmax(((1fr)), 2fr)]",
        "[false, 1fr]",
    ] {
        let invalid = source.replace("[100% - 12px, 1fr] } }", &format!("{columns} }} }}"));
        assert!(
            parse_blueprint(&invalid).unwrap().compile(&[]).is_err(),
            "{columns}"
        );
        let invalid = format!(
            "@fret(1)\nextern flag: Bool\ntemplate Main {{ grid {{ columns: {columns} }} }}"
        );
        assert!(
            parse_blueprint(&invalid).unwrap().compile(&[]).is_err(),
            "{columns}"
        );
        let invalid = source.replace("tracks: [100% - 12px, 1fr]", &format!("tracks: {columns}"));
        assert!(
            parse_blueprint(&invalid).unwrap().compile(&[]).is_err(),
            "{columns}"
        );
    }
}

#[test]
fn size_and_tracks_have_typed_descriptor_properties() {
    let grid = BUILTIN_TAGS.iter().find(|spec| spec.tag == "grid").unwrap();
    let descriptor = grid.descriptor("fret", 1, "grid");
    let descriptor = TagDescriptor::from_json(&descriptor.canonical_json()).unwrap();
    for (name, kind) in [
        ("width", "Size"),
        ("flex-basis", "Size"),
        ("grid-template-columns", "List<TrackSize>"),
        ("grid-template-rows", "List<TrackSize>"),
        ("columns", "List<TrackSize>"),
        ("rows", "List<TrackSize>"),
    ] {
        let property = descriptor
            .effective_property(name)
            .unwrap_or_else(|| panic!("missing descriptor property {name}"));
        assert_eq!(property.kind, kind, "{name}");
    }
}

struct Prompts;

impl Localizer for Prompts {
    fn revision(&self) -> u64 {
        1
    }

    fn locale(&self) -> &str {
        "en"
    }

    fn direction(&self) -> Direction {
        Direction::Ltr
    }

    fn format(&self, _: &L10nRequest<'_>, _: &mut String) -> bool {
        false
    }

    fn format_inline(
        &self,
        _: &L10nRequest<'_>,
        names: &[SmolStr],
        parts: &mut Vec<LocalizedPart>,
    ) -> bool {
        assert_eq!(names, &["key"]);
        parts.extend([
            LocalizedPart::Inline("key".into()),
            LocalizedPart::Text(" to cast".into()),
        ]);
        true
    }

    fn input_prompt(&self, action: &str, _: &str, _: bool) -> Option<InputPrompt> {
        assert_eq!(action, "hud.cast");
        Some(InputPrompt {
            width: 20.0,
            height: 12.0,
            alt: "A".into(),
        })
    }
}

#[test]
fn structured_spans_and_localized_prompts_share_geometry_and_accessible_text() {
    let source = r#"@fret(1)
action cast(slot: Int) = "hud.cast"
template Main {
    rich_text(rich_spans([
        span("Ré ", color: #f00, weight: 650, size: 14px, underline: true),
        input_prompt(cast, alt: "Cross"),
        span("着", strikethrough: true),
    ])) { key: "structured" }
    rich_text(t("hud.cast", inline: { key: input_prompt(cast) })) { key: "localized" }
}
"#;
    let mut tree = UiTree::new();
    let surface = tree.spawn(NodeKind::Box, NodeStyle::default());
    let _ = tree.dispatch(
        surface,
        InputEvent::Confirm {
            device: ActiveInputDevice::Gamepad,
            seat: SeatId::PRIMARY,
        },
        Default::default(),
    );
    let mut store = DataStore::new();
    store.set_localizer(Some(Box::new(Prompts)));
    let mount = parse_blueprint(source)
        .unwrap()
        .compile(&[])
        .unwrap()
        .mount(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                environment: EnvironmentScope::Shared(surface),
                ..MountOptions::default()
            },
        )
        .unwrap();
    for (key, rendered, alt, index) in [
        ("structured", "Ré \u{fffc}着", "Ré Cross着", "Ré ".len()),
        ("localized", "\u{fffc} to cast", "A to cast", 0),
    ] {
        let node = tree.find_by_key(mount.root(), key).unwrap();
        let Some(NodeKind::RichText(rich)) = tree.kind(node) else {
            panic!("expected rich text for {key}");
        };
        assert_eq!(rich.text, rendered);
        let [inline] = rich.inline_boxes.as_slice() else {
            panic!("expected one inline prompt for {key}");
        };
        assert_eq!(
            (inline.index, inline.width, inline.height),
            (index, 20.0, 12.0)
        );
        assert_eq!(
            tree.semantic_node(node).unwrap().label.as_deref(),
            Some(alt)
        );
        if key == "structured" {
            let [first, last] = rich.spans.as_slice() else {
                panic!("expected two styled spans");
            };
            assert_eq!(first.range, 0..index);
            assert_eq!(first.color, Color::from_hex("#f00"));
            assert_eq!(first.weight.unwrap().value(), 650.0);
            assert_eq!(first.size, Some(14.0));
            assert!(first.underline);
            assert_eq!(last.range, "Ré \u{fffc}".len()..rendered.len());
            assert!(last.strikethrough);
        }
    }
}

struct RevisablePrompts(Arc<AtomicU64>);

impl Localizer for RevisablePrompts {
    fn revision(&self) -> u64 {
        self.0.load(Ordering::Relaxed)
    }

    fn locale(&self) -> &str {
        "en"
    }

    fn direction(&self) -> Direction {
        Direction::Ltr
    }

    fn format(&self, _: &L10nRequest<'_>, _: &mut String) -> bool {
        false
    }

    fn input_prompt(&self, action: &str, _: &str, _: bool) -> Option<InputPrompt> {
        assert_eq!(action, "hud.cast");
        let (width, height, alt) = match self.revision() {
            1 => (20.0, 12.0, "A"),
            _ => (32.0, 18.0, "Cross"),
        };
        Some(InputPrompt {
            width,
            height,
            alt: alt.into(),
        })
    }
}

#[test]
fn rich_text_bindings_refresh_prompt_geometry_and_accessibility_on_locale_revision() {
    let source = r#"@fret(1)
action cast() = "hud.cast"
template Prompt {
    param content: RichText
    out projection: RichText = content
    rich_text(projection) { key: "prompt" }
}
template Main {
    computed content: RichText = rich_spans([span("Press "), input_prompt(cast)])
    let label: RichText = content
    Prompt(content: label)
}
"#;
    let program = parse_blueprint(source).unwrap().compile(&[]).unwrap();
    let revision = Arc::new(AtomicU64::new(1));
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    store.set_localizer(Some(Box::new(RevisablePrompts(Arc::clone(&revision)))));
    let mut mount = program
        .mount(&mut tree, &mut store, "Main", MountOptions::default())
        .unwrap();
    let node = tree.find_by_key(mount.root(), "prompt").unwrap();
    let check = |tree: &UiTree, width, height, alt| {
        let Some(NodeKind::RichText(rich)) = tree.kind(node) else {
            panic!("expected rich text");
        };
        assert_eq!(rich.text, "Press \u{fffc}");
        assert_eq!(rich.inline_boxes.len(), 1);
        let inline = &rich.inline_boxes[0];
        assert_eq!(
            (inline.index, inline.width, inline.height),
            (6, width, height)
        );
        assert_eq!(
            tree.semantic_node(node).unwrap().label.as_deref(),
            Some(alt)
        );
    };
    check(&tree, 20.0, 12.0, "Press A");
    revision.store(2, Ordering::Relaxed);
    mount.flush(&mut tree, &mut store).unwrap();
    check(&tree, 32.0, 18.0, "Press Cross");
}

#[test]
fn plain_structured_spans_work_without_a_localizer_and_require_typed_styles() {
    let expr = CompiledExpr::compile_expr_with_access(
        r#"rich_spans([span("One"), span(" two", underline: true)])"#,
        |_| Err(PathAccessError::InvalidPath),
    )
    .unwrap();
    let value = expr
        .try_evaluate(&[], None, &mut EvalScratch::default())
        .unwrap();
    assert_eq!(
        value
            .as_object()
            .unwrap()
            .get("alt")
            .and_then(UiValue::as_str),
        Some("One two")
    );
    for invalid in [
        "span(1)",
        r#"span("text", weight: true)"#,
        r#"span("text", size: 50%)"#,
        r#"span("text", typo: true)"#,
        r#"span("text", underline: true, underline: false)"#,
    ] {
        assert!(
            CompiledExpr::compile_expr_with_access(invalid, |_| unreachable!()).is_err(),
            "{invalid}"
        );
    }
}
