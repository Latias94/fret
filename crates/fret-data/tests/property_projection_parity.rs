//! Compiler schema parity and behavioral projection through verified v1 bundles.

#![cfg(feature = "source")]

use std::{collections::BTreeSet, fmt::Write};

use fret_compiler::{
    CompileOptions, CompileOutput, MemoryPackageFs, Severity, compile_package,
    contract::{
        BUILTIN_PROPERTY_KEYWORDS, COMMON_PROPERTIES, CONTROLLER_KEYWORDS, ELEMENT_PROPERTIES,
    },
};
use fret_core::{
    ChangeSource, CursorIcon, EventKind, NodeId, NodeKind, NodeStyle, PseudoState, UiAction,
    UiTree,
    input::TouchAction,
    layout::{
        AlignItems, AxisSizing, Direction, DisplayMode, LayoutPass, Length, Overflow,
        ViewportMetrics,
    },
    paint::{PaintCache, extract_draw_list},
    semantics::SemanticsRole,
    text::{EnterKeyHint, FontStyle, FontWeight, InputMode, TextLayoutCache, VisibleCharsMode},
};
use fret_data::{
    DataStore, SurfaceEnvironment, UiValue,
    i18n::{InputPrompt, L10nRequest, Localizer},
    runtime::{BundleMountOptions, FretBundle, ModArchive, MountedBundle},
};
use fret_loader::{
    MountProfile, SafeBytes, SectionKind, blake3_64,
    schema::{AnchorKeyword, AnimProp, BuiltinProp},
};
use fret_render::{
    BlendMode, BorderStyle, Color, DrawCmd, DrawList, TextureFit, TextureId, TextureSampling,
};

#[test]
fn compiler_property_domains_cover_the_schema() {
    // Text-editor paint keys are the schema's extra style-block properties.
    let common: BTreeSet<_> = COMMON_PROPERTIES.iter().copied().collect();
    let elements: BTreeSet<_> = ELEMENT_PROPERTIES
        .iter()
        .flat_map(|(_, props)| props.iter().copied())
        .collect();
    let style = BuiltinProp::STYLE_EXTRA_NAMES;
    let compiler: BTreeSet<_> = common
        .iter()
        .chain(&elements)
        .copied()
        .chain(style.iter().copied())
        .collect();
    let schema: BTreeSet<_> = BuiltinProp::ALL.iter().map(|prop| prop.as_str()).collect();
    assert_eq!(schema.len(), BuiltinProp::ALL.len());
    assert_eq!(compiler, schema);
    assert_eq!(
        common,
        schema
            .iter()
            .copied()
            .filter(|name| BuiltinProp::from_name(name).unwrap().is_common())
            .collect()
    );
    assert_eq!(
        elements
            .difference(&common)
            .copied()
            .collect::<BTreeSet<_>>(),
        BuiltinProp::ELEMENT_ONLY_NAMES.iter().copied().collect()
    );

    let colors = ["#369", "#a6e", "#fd2"];
    assert_eq!(style.len(), colors.len());
    let mut source = String::from("@fret(1)\nskin EditorInk {\n");
    for (property, ink) in style.iter().zip(colors) {
        writeln!(source, "    {property}: {ink}").unwrap();
    }
    source.push_str("}\nexport component Main() { text_input &editor(skin: EditorInk) }\n");
    let mut scene = Scene::new(
        &app(&source),
        DataStore::new(),
        BundleMountOptions::default(),
    );
    scene.flush();
    let ink = scene.tree.text_style(scene.node("editor")).unwrap();
    assert_eq!(
        [ink.caret_color, ink.selection_color, ink.placeholder_color],
        colors.map(|ink| Some(color(ink)))
    );
}

#[test]
fn core_authored_enum_tables_match_compiler_closed_keyword_domains() {
    let keywords = |name: &str| -> BTreeSet<&str> {
        BUILTIN_PROPERTY_KEYWORDS
            .iter()
            .find_map(|&(prop, cases)| (prop == name).then_some(cases))
            .unwrap_or_else(|| panic!("missing BUILTIN_PROPERTY_KEYWORDS entry for `{name}`"))
            .iter()
            .copied()
            .collect()
    };

    for (prop, core_names) in [
        ("role", SemanticsRole::AUTHORED_NAMES),
        ("a11y_role", SemanticsRole::AUTHORED_NAMES),
        ("cursor", CursorIcon::AUTHORED_NAMES),
        ("input_mode", InputMode::AUTHORED_NAMES),
        ("enter_key_hint", EnterKeyHint::AUTHORED_NAMES),
        ("touch_action", TouchAction::AUTHORED_NAMES),
    ] {
        let allowed = keywords(prop);
        for &authored in core_names {
            let snake = authored.replace('-', "_");
            assert!(
                allowed.contains(snake.as_str()),
                "`fret-core` authored name `{authored}` (snake `{snake}`) is missing from compiler closed keyword table for `{prop}`"
            );
        }
    }
}

#[test]
fn controller_keyword_contract_stays_in_sync_with_runtime_decoder() {
    // Every controller keyword table in `fret-compiler` must be non-empty and
    // contain only valid snake_case identifiers for the bundle's control keyword decoder.
    let expected_keys: BTreeSet<&str> = [
        "orientation",
        "collision",
        "activation",
        "visibility",
        "pattern",
        "selection_fallback",
        "keep_lifecycle",
        "indicator_space",
        "cue_haptic",
        "side",
        "align",
        "swipe_direction",
        "selection_mode",
    ]
    .into_iter()
    .collect();
    let actual_keys: BTreeSet<&str> = CONTROLLER_KEYWORDS.iter().map(|&(k, _)| k).collect();
    assert_eq!(actual_keys, expected_keys);
    for &(prop, cases) in CONTROLLER_KEYWORDS {
        assert!(!cases.is_empty(), "empty keyword list for `{prop}`");
        for &case in cases {
            assert!(
                !case.contains('-'),
                "controller keyword `{prop}` case `{case}` must be snake_case"
            );
        }
    }
}

const APP_MANIFEST: &str =
    "[package]\nname = 'projection'\nversion = '1.0.0'\nrole = 'app'\nentry = 'main.fret'\n";
const IMAGE: &str = "assets/photo.png";
const FONT: &[u8] = include_bytes!("../../../registries/fret-ui-app/fonts/InterVariable.ttf");

fn package(source: &str, manifest_suffix: &str) -> MemoryPackageFs {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text("fret.toml", format!("{APP_MANIFEST}{manifest_suffix}"));
    fs.insert_text("main.fret", source);
    fs
}

fn compile(fs: &MemoryPackageFs) -> CompileOutput {
    compile_package(fs, "", None, &CompileOptions::default())
}

fn load(output: CompileOutput) -> FretBundle {
    assert!(
        output
            .diagnostics
            .iter()
            .all(|issue| issue.severity != Severity::Error),
        "{:#?}",
        output.diagnostics
    );
    let bytes = output.fretb.expect("compiler must emit an App bundle");
    FretBundle::from_fretb(&bytes, &MountProfile::default()).expect("load ABI v1 bundle")
}

fn app(source: &str) -> FretBundle {
    load(compile(&package(source, "")))
}

fn image_app(source: &str) -> (FretBundle, [([u8; 16], TextureId); 1]) {
    let mut fs = package(source, "[assets]\ninclude = ['assets/photo.png']\n");
    fs.insert_bytes(IMAGE, image_header());
    let bundle = load(compile(&fs));
    let textures = [(bundle.asset(0).unwrap().digest, TextureId(7))];
    (bundle, textures)
}

fn image_header() -> Vec<u8> {
    // Only the dimensions are needed for ABI verification. The host supplies the texture ID.
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    png.extend_from_slice(&32u32.to_be_bytes());
    png.extend_from_slice(&16u32.to_be_bytes());
    png
}

struct Scene {
    tree: UiTree,
    store: DataStore,
    mount: MountedBundle,
}

impl Scene {
    fn new(bundle: &FretBundle, mut store: DataStore, options: BundleMountOptions<'_>) -> Self {
        let mut tree = UiTree::new();
        let mount = bundle
            .mount("Main", &mut tree, &mut store, options)
            .expect("mount ABI v1 bundle");
        Self { tree, store, mount }
    }

    fn from_source(source: &str) -> Self {
        Self::new(
            &app(source),
            DataStore::new(),
            BundleMountOptions::default(),
        )
    }

    fn node(&self, name: &str) -> NodeId {
        self.mount
            .named_node(name)
            .unwrap_or_else(|| panic!("missing node &{name}"))
    }

    fn style(&self, name: &str) -> NodeStyle {
        self.tree.style(self.node(name)).unwrap()
    }

    fn flush(&mut self) {
        self.mount
            .flush(&mut self.tree, &mut self.store)
            .expect("flush bundle");
    }

    fn layout(&mut self, width: f32, height: f32) {
        self.tree
            .layout(LayoutPass::new(ViewportMetrics::new([width, height])));
    }

    fn draw(&self) -> DrawList {
        let mut list = DrawList::new();
        extract_draw_list(
            &self.tree,
            self.mount.root(),
            &mut TextLayoutCache::new(),
            &mut PaintCache::new(),
            1.0,
            &mut list,
        );
        list
    }
}

fn color(hex: &str) -> Color {
    Color::from_hex(hex).unwrap()
}

fn text_cache() -> TextLayoutCache {
    let mut text = TextLayoutCache::new();
    assert_eq!(text.register_font_bytes(FONT), 1);
    text
}

#[test]
fn border_colors_resolve_physical_and_logical_edges_in_ltr_and_rtl() {
    for (direction, [left, right]) in [("ltr", ["#00f", "#ff0"]), ("rtl", ["#ff0", "#00f"])] {
        let mut scene = Scene::from_source(&format!(
            r##"@fret(1)
export component Main() {{
    frame &card(w: 60px, h: 40px, direction: .{direction}, border_width: 2px,
        border_left_color: #f00, border_right_color: #0f0,
        border_top_color: #f0f, border_bottom_color: #0ff,
        border_start_color: #00f, border_end_color: #ff0)
}}
"##
        ));
        let style = scene.style("card");
        assert_eq!(
            style.border_color_overrides,
            ["#f00", "#0f0", "#f0f", "#0ff"].map(|hex| Some(color(hex))),
            "{direction}"
        );
        assert_eq!(
            style.border_inline_colors,
            ["#00f", "#ff0"].map(|hex| Some(color(hex))),
            "{direction}"
        );
        scene.layout(60.0, 40.0);
        let list = scene.draw();
        let colors: Vec<_> = list
            .commands()
            .iter()
            .filter_map(|command| {
                let DrawCmd::SdfQuad {
                    paint: Some(paint), ..
                } = command
                else {
                    return None;
                };
                list.decoration(list.quad_paint(*paint)?.decoration?)?
                    .border_colors
            })
            .map(|colors| colors.to_array())
            .collect();
        assert_eq!(
            colors,
            [[left, right, "#f0f", "#0ff"].map(color)],
            "{direction}"
        );
    }
}

#[test]
fn text_reveal_modes_and_test_id_reach_retained_nodes() {
    let scene = Scene::from_source(
        r#"@fret(1)
export component Main() {
    col {
        frame &target(test_id: "projection-target")
        text &before_string("hello world", visible_chars: 3, visible_chars_mode: "before_shaping")
        text &after_string("hello world", visible_chars: 3, visible_chars_mode: "after_shaping")
        text &before_dot("hello world", visible_chars: 3, visible_chars_mode: .before_shaping)
        text &after_dot("hello world", visible_chars: 3, visible_chars_mode: .after_shaping)
    }
}
"#,
    );
    for (name, mode) in [
        ("before_string", VisibleCharsMode::BeforeShaping),
        ("after_string", VisibleCharsMode::AfterShaping),
        ("before_dot", VisibleCharsMode::BeforeShaping),
        ("after_dot", VisibleCharsMode::AfterShaping),
    ] {
        let style = scene.tree.text_style(scene.node(name)).unwrap();
        assert_eq!(style.visible_chars, Some(3), "{name}");
        assert_eq!(style.visible_chars_mode, mode, "{name}");
    }
    assert_eq!(
        scene
            .tree
            .authored_semantics(scene.node("target"))
            .unwrap()
            .test_id
            .as_deref(),
        Some("projection-target")
    );
}

#[test]
fn pixel_snap_keywords_and_booleans_reach_retained_style() {
    let scene = Scene::from_source(
        r#"@fret(1)
export component Main() {
    col {
        frame &automatic(pixel_snap: .auto)
        frame &off(pixel_snap: false)
        frame &enabled(pixel_snap: true)
        frame &unsnapped(pixel_snap: .none)
    }
}
"#,
    );
    for (name, snap) in [
        ("automatic", None),
        ("off", Some(false)),
        ("enabled", Some(true)),
        ("unsnapped", Some(false)),
    ] {
        assert_eq!(scene.style(name).pixel_snap, snap, "{name}");
    }
}

#[test]
fn image_and_viewport_resolve_sampling_and_scale_down() {
    let (bundle, textures) = image_app(
        r#"@fret(1)
export component Main() {
    col {
        image &image_near(asset("assets/photo.png"), size: 40px, fit: .scale_down, sampling: .nearest)
        image &image_linear(asset("assets/photo.png"), size: 40px, sampling: .linear)
        viewport &view_near(texture: asset("assets/photo.png"), size: 40px, sampling: .nearest)
        viewport &view_linear(texture: asset("assets/photo.png"), size: 40px, sampling: .linear)
    }
}
"#,
    );
    let scene = Scene::new(
        &bundle,
        DataStore::new(),
        BundleMountOptions {
            textures: &textures,
            ..Default::default()
        },
    );
    for (name, sampling) in [
        ("image_near", TextureSampling::Nearest),
        ("image_linear", TextureSampling::Linear),
        ("view_near", TextureSampling::Nearest),
        ("view_linear", TextureSampling::Linear),
    ] {
        assert_eq!(scene.style(name).texture_sampling, sampling, "{name}");
    }
    let image = scene.node("image_near");
    assert!(matches!(
        scene.tree.kind(image),
        Some(NodeKind::Sprite {
            texture: TextureId(7),
            ..
        })
    ));
    assert_eq!(scene.tree.sprite_fit(image), TextureFit::ScaleDown);
}

#[test]
fn anchors_resolve_logical_and_physical_positions() {
    use AlignItems as A;
    use AnchorKeyword as K;

    for (direction, left, right) in [("ltr", A::START, A::END), ("rtl", A::END, A::START)] {
        let mut source = format!(
            "@fret(1)\nexport component Main() {{\n    stack(direction: .{direction}, size: 100px) {{\n"
        );
        for anchor in K::ALL {
            let name = anchor.as_str();
            writeln!(source, "        frame &anchor_{name}(anchor: .{name})").unwrap();
        }
        source.push_str("    }\n}\n");
        let scene = Scene::from_source(&source);
        for &anchor in K::ALL {
            let (horizontal, vertical) = match anchor {
                K::TopStart => (A::START, A::START),
                K::Top | K::TopCenter => (A::CENTER, A::START),
                K::TopEnd => (A::END, A::START),
                K::Start => (A::START, A::CENTER),
                K::Center => (A::CENTER, A::CENTER),
                K::End => (A::END, A::CENTER),
                K::BottomStart => (A::START, A::END),
                K::Bottom | K::BottomCenter => (A::CENTER, A::END),
                K::BottomEnd => (A::END, A::END),
                K::Fill => (A::STRETCH, A::STRETCH),
                K::TopLeft => (left, A::START),
                K::TopRight => (right, A::START),
                K::BottomLeft => (left, A::END),
                K::BottomRight => (right, A::END),
                K::Left => (left, A::CENTER),
                K::Right => (right, A::CENTER),
            };
            let style = scene.style(&format!("anchor_{}", anchor.as_str()));
            assert_eq!(
                (style.justify_self, style.align_self),
                (Some(horizontal), Some(vertical)),
                "{direction} {anchor:?}"
            );
        }
    }
}

#[test]
fn scroll_axis_and_ensure_visible_reveal_a_key_once_per_change() {
    let bundle = app(r#"@fret(1)
extern readonly target: String? = "target"
export component Main() {
    scroll_view &lane(axis: .row, w: 100px, h: 40px, ensure_visible_key: target) {
        frame(key: "first", w: 100px, h: 40px)
        frame(w: 100px, h: 40px)
        frame(item_key: "last", w: 100px, h: 40px)
    }
}
"#);
    let mut store = DataStore::new();
    let target = store.path("target");
    assert!(store.set(target, "last".into()));
    let mut scene = Scene::new(
        &bundle,
        store,
        BundleMountOptions {
            extern_paths: &[target],
            ..Default::default()
        },
    );
    let lane = scene.node("lane");
    assert_eq!(scene.tree.scroll_axes(lane), [true, false]);
    scene.layout(100.0, 40.0);
    scene.flush();
    assert_eq!(scene.tree.scroll_offset(lane), [200.0, 0.0]);
    assert!(scene.tree.set_scroll_offset(lane, [50.0, 0.0]));
    scene.flush();
    assert_eq!(scene.tree.scroll_offset(lane), [50.0, 0.0]);
    assert!(scene.store.set(target, "first".into()));
    scene.flush();
    assert_eq!(scene.tree.scroll_offset(lane), [0.0, 0.0]);
}

#[test]
fn portal_projects_blur_and_wheel_dismissal_independently() {
    let bundle = app(r#"@fret(1)
extern readonly blur: Bool = "blur"
extern readonly wheel: Bool = "wheel"
export component Main() {
    stack &host(size: 100px) @portal_host(space: .local, clip: .panel, modal: .local) {
        frame &overlay(size: 16px, layer: .popover, dismiss_on_blur: blur, dismiss_on_wheel: wheel)
            @portal(to: &host)
    }
}
"#);
    let mut store = DataStore::new();
    let blur = store.path("blur");
    let wheel = store.path("wheel");
    assert!(store.set(blur, false.into()));
    assert!(store.set(wheel, false.into()));
    let mut scene = Scene::new(
        &bundle,
        store,
        BundleMountOptions {
            extern_paths: &[blur, wheel],
            ..Default::default()
        },
    );
    scene.layout(100.0, 100.0);
    let overlay = scene.node("overlay");
    for (want_blur, want_wheel) in [
        (false, false),
        (true, false),
        (false, true),
        (true, true),
        (false, false),
    ] {
        let _ = scene.store.set(blur, want_blur.into());
        let _ = scene.store.set(wheel, want_wheel.into());
        scene.flush();
        let layer = scene
            .tree
            .surface_layers(scene.mount.root())
            .find(|layer| layer.root == overlay)
            .expect("portal layer");
        assert_eq!(
            (layer.dismiss_on_blur, layer.dismiss_on_wheel),
            (want_blur, want_wheel)
        );
    }
}

#[test]
fn builtin_keyword_domains_survive_the_bundle_and_reach_runtime_projection() {
    use fret_core::{
        layout::{JustifyContent, LayoutDirection, OverscrollBehavior, Size},
        semantics::{LiveRegion, Orientation},
        text::{Alignment, ResolvedTextStyle},
    };
    use fret_render::{BackgroundClip, Isolation};

    let representatives = [
        ("display", "none"),
        ("bg_clip", "padding_box"),
        ("border_style", "dashed"),
        ("direction", "rtl"),
        ("overflow", "clip"),
        ("overflow_x", "scroll"),
        ("overflow_y", "auto"),
        ("overscroll", "contain"),
        ("dir", "col"),
        ("axis", "row"),
        ("align", "end"),
        ("align_x", "center"),
        ("align_y", "baseline"),
        ("distribute", "space_evenly"),
        ("self_align", "center"),
        ("self_align_x", "end"),
        ("self_align_y", "stretch"),
        ("self_cross_align", "baseline"),
        ("anchor", "bottom_end"),
        ("blend_mode", "multiply"),
        ("isolation", "isolate"),
        ("text_align", "justify"),
        ("font_style", "italic"),
        ("font_numeric", "tabular"),
        ("overflow_wrap", "anywhere"),
        ("typography_boundary", "reset"),
        ("visible_chars_mode", "before_shaping"),
        ("hit", "force"),
        ("focus_mode", "click"),
        ("focusable", "accessibility"),
        ("fit", "scale_down"),
        ("pixel_snap", "none"),
        ("sampling", "nearest"),
        ("nine_slice_x", "tile"),
        ("nine_slice_y", "tile_fit"),
        ("a11y", "decorative"),
        ("role", "button"),
        ("a11y_role", "heading"),
        ("a11y_live", "polite"),
        ("aria_live", "assertive"),
        ("aria_orientation", "vertical"),
        ("aria_sort", "descending"),
        ("aria_current", "page"),
        ("cursor", "pointer"),
        ("ime_purpose", "email"),
        ("input_mode", "numeric"),
        ("enter_key_hint", "search"),
        ("drag_effect", "copy"),
        ("drop_zones", "vertical"),
        ("touch_action", "pan_x"),
        ("layer", "popover"),
        ("safe_area", "title"),
        ("fill_rule", "evenodd"),
        ("stroke_linecap", "round"),
        ("stroke_linejoin", "bevel"),
        ("truncate", "ellipsis"),
    ];
    assert_eq!(
        representatives
            .iter()
            .map(|&(prop, _)| prop)
            .collect::<BTreeSet<_>>(),
        BUILTIN_PROPERTY_KEYWORDS
            .iter()
            .map(|&(prop, _)| prop)
            .collect(),
    );
    let mut source =
        String::from("@fret(1)\nexport component Main() {\n    stack(size: 240px) {\n");
    for &(prop, keyword) in &representatives {
        assert!(
            BUILTIN_PROPERTY_KEYWORDS
                .iter()
                .any(|&(name, cases)| name == prop && cases.contains(&keyword)),
            "{prop}: .{keyword}"
        );
        let (tag, args) = match prop {
            "dir" => ("flow", ""),
            "axis" => ("scroll_view", ""),
            "fit" | "sampling" => ("image", "asset(\"assets/photo.png\"), "),
            "nine_slice_x" | "nine_slice_y" => {
                ("nine_slice", "texture: asset(\"assets/photo.png\"), ")
            }
            "fill_rule" | "stroke_linecap" | "stroke_linejoin" => {
                ("icon", "path: \"M0 0 L8 0 L8 8 Z\", ")
            }
            "safe_area" => ("hud_layer", ""),
            "visible_chars_mode" | "truncate" | "text_align" | "font_style" | "font_numeric"
            | "overflow_wrap" => ("text", "\"A sample\", "),
            "ime_purpose" | "input_mode" | "enter_key_hint" => ("text_input", ""),
            _ => ("row", ""),
        };
        let size = if tag == "text" {
            "w: .fit, h: .fit"
        } else {
            "size: 40px"
        };
        writeln!(
            source,
            "        {tag} &case_{prop}({args}{size}, {prop}: .{keyword})"
        )
        .unwrap();
    }
    source.push_str("    }\n}\n");
    let (bundle, textures) = image_app(&source);
    let mut scene = Scene::new(
        &bundle,
        DataStore::new(),
        BundleMountOptions {
            textures: &textures,
            capture_properties: true,
            ..Default::default()
        },
    );
    let mut mismatches = Vec::new();
    for (prop, keyword) in representatives {
        if prop == "display" {
            continue;
        }
        let node = scene.node(&format!("case_{prop}"));
        let value = if prop == "align" {
            keyword.into()
        } else {
            UiValue::U64(blake3_64(keyword.as_bytes()))
        };
        let actual = scene.mount.active_property(&scene.store, node, prop);
        if actual != Some(&value) {
            mismatches.push((prop, keyword, actual, value));
        }
    }
    assert!(mismatches.is_empty(), "{mismatches:?}");
    assert_eq!(scene.style("case_display").display_mode, DisplayMode::None);
    assert_eq!(scene.style("case_overflow").overflow_x, Overflow::Clip);
    assert_eq!(scene.style("case_overflow").overflow_y, Overflow::Clip);
    assert_eq!(scene.style("case_overflow_x").overflow_x, Overflow::Scroll);
    assert_eq!(scene.style("case_overflow_y").overflow_y, Overflow::Auto);
    assert_eq!(
        scene.style("case_overscroll").overscroll_behavior,
        OverscrollBehavior::Contain
    );
    assert_eq!(
        scene.style("case_direction").direction,
        LayoutDirection::Rtl
    );
    assert_eq!(
        scene
            .style("case_bg_clip")
            .decoration
            .unwrap()
            .background_clip,
        BackgroundClip::PaddingBox
    );
    assert_eq!(
        scene
            .style("case_border_style")
            .decoration
            .unwrap()
            .border_style,
        BorderStyle::Dashed
    );
    assert_eq!(
        scene.style("case_blend_mode").blend_mode,
        BlendMode::Multiply
    );
    assert_eq!(scene.style("case_isolation").isolation, Isolation::Isolate);
    assert_eq!(scene.style("case_align").align_items, AlignItems::END);
    assert_eq!(
        scene.style("case_align_x").justify_content,
        JustifyContent::CENTER
    );
    assert_eq!(
        scene.style("case_align_y").align_items,
        AlignItems::BASELINE
    );
    assert_eq!(
        scene.style("case_distribute").justify_content,
        JustifyContent::SPACE_EVENLY
    );
    assert_eq!(
        scene.tree.scroll_axes(scene.node("case_axis")),
        [true, false]
    );
    assert_eq!(
        scene.tree.sprite_fit(scene.node("case_fit")),
        TextureFit::ScaleDown
    );
    assert_eq!(
        scene.style("case_sampling").texture_sampling,
        TextureSampling::Nearest
    );
    assert_eq!(scene.style("case_cursor").cursor, Some(CursorIcon::Pointer));
    assert_eq!(
        scene.style("case_touch_action").touch_action,
        TouchAction::PanX
    );
    let semantics = |property| scene.tree.authored_semantics(scene.node(property)).unwrap();
    assert_eq!(semantics("case_role").role, SemanticsRole::Button);
    assert_eq!(semantics("case_a11y_role").role, SemanticsRole::Heading);
    assert_eq!(semantics("case_a11y_live").live, Some(LiveRegion::Polite));
    assert_eq!(
        semantics("case_aria_live").live,
        Some(LiveRegion::Assertive)
    );
    assert_eq!(
        semantics("case_aria_orientation").orientation,
        Some(Orientation::Vertical)
    );

    let [slanted, tabular, justified] =
        ["case_font_style", "case_font_numeric", "case_text_align"].map(|name| scene.node(name));
    let mut measured = [false; 3];
    let mut measure = |node, _: &NodeKind, style: ResolvedTextStyle<'_>, _, _| {
        if node == slanted {
            assert_eq!(style.font_style, FontStyle::Italic);
            measured[0] = true;
        } else if node == tabular {
            assert!(style.tabular_nums);
            measured[1] = true;
        } else if node == justified {
            assert_eq!(style.alignment, Alignment::Justify);
            measured[2] = true;
        }
        Size {
            width: 48.0,
            height: 16.0,
        }
    };
    scene
        .tree
        .layout(LayoutPass::new(ViewportMetrics::new([240.0, 240.0])).with_measure(&mut measure));
    assert_eq!(measured, [true; 3]);
}

#[test]
fn every_controller_keyword_decodes_to_its_runtime_property_value() {
    let mut source = String::from("@fret(1)\nexport component Main() {\n    col {\n");
    let mut expected = Vec::new();
    for &(prop, cases) in CONTROLLER_KEYWORDS {
        let tag = match prop {
            "orientation" | "collision" => "slider",
            "activation" | "selection_fallback" | "keep_lifecycle" | "indicator_space" => "tabs",
            "visibility" => "scroll_bar",
            "pattern" => "pin_input",
            "cue_haptic" => "button",
            "side" | "align" => "popover",
            "swipe_direction" => "toast_viewport",
            "selection_mode" => "tree_view",
            _ => panic!("missing receiver for controller keyword `{prop}`"),
        };
        for &keyword in cases {
            let handle = format!("case_{}", expected.len());
            writeln!(source, "        {tag} &{handle}({prop}: .{keyword})").unwrap();
            expected.push((handle, prop, keyword));
        }
    }
    source.push_str("    }\n}\n");
    let scene = Scene::new(
        &app(&source),
        DataStore::new(),
        BundleMountOptions {
            capture_properties: true,
            ..Default::default()
        },
    );
    for (handle, prop, keyword) in expected {
        assert_eq!(
            scene
                .mount
                .active_property(&scene.store, scene.node(&handle), prop),
            Some(&keyword.into()),
            "{prop}: .{keyword}"
        );
    }
}

#[test]
fn dynamic_null_clears_background_to_default_and_can_restore_the_value() {
    let bundle = app(r##"@fret(1)
extern readonly clear: Bool = "clear"
export component Main() {
    frame &card(size: 48px, bg: clear ? null : #369)
}
"##);
    let mut store = DataStore::new();
    let clear = store.path("clear");
    assert!(store.set(clear, false.into()));
    let mut scene = Scene::new(
        &bundle,
        store,
        BundleMountOptions {
            extern_paths: &[clear],
            ..Default::default()
        },
    );
    let card = scene.node("card");
    assert_eq!(scene.style("card").background, color("#369"));
    for (clear_style, expected) in [
        (true, NodeStyle::default().background),
        (false, color("#369")),
    ] {
        assert!(scene.store.set(clear, clear_style.into()));
        scene.flush();
        assert_eq!(scene.node("card"), card);
        assert_eq!(scene.style("card").background, expected);
    }
}

#[test]
fn explicit_boolean_node_properties_override_skin_defaults() {
    let scene = Scene::from_source(
        r#"@fret(1)
skin Defaults { visible: false; cross_stretch: true }
export component Main() {
    col {
        row &explicit(skin: Defaults, visible: true, cross_stretch: false)
        row &from_skin(skin: Defaults)
    }
}
"#,
    );
    assert_eq!(scene.style("from_skin").display_mode, DisplayMode::None);
    assert_eq!(scene.style("from_skin").align_items, AlignItems::STRETCH);
    assert_eq!(scene.style("explicit").display_mode, DisplayMode::Auto);
    assert_eq!(scene.style("explicit").align_items, AlignItems::START);
}

#[derive(Clone, Default)]
struct Prompts(std::sync::Arc<std::sync::atomic::AtomicUsize>);

impl Localizer for Prompts {
    fn revision(&self) -> u64 {
        0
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
        assert_eq!(action, "accept");
        self.0.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        Some(InputPrompt {
            width: 16.0,
            height: 16.0,
            alt: "Enter".into(),
        })
    }
}

#[test]
fn event_vm_reads_current_context_and_routes_bare_component_emit() {
    let mut fs = package(
        r#"@fret(1)
tokens Metrics { step: Int = 5 }
theme boosted for Metrics { step = 17 }
action accept()
action observed(step: Int, width: Number, height: Number, reduced: Bool, white: Number, label: String)
component Trigger() {
    event snapshot(step: Int, width: Number, height: Number, reduced: Bool, white: Number, label: String)
    row(key: "trigger", w: 80px, h: 30px) {
        on click => {
            let prompt = input_prompt(accept)
            emit snapshot(step: $Metrics.step, width: $view.w / 1px, height: $view.h / 1px,
                reduced: $env.prefers_reduced_motion, white: $env.sdr_white_scale,
                label: t("ready", args: { target: "Fret" }))
        }
    }
}
export component Main() {
    col @theme(apply: $env.prefers_high_contrast ? Metrics : boosted) {
        Trigger() {
            on snapshot(step, width, height, reduced, white, label) =>
                emit observed(step: step, width: width, height: height, reduced: reduced, white: white, label: label)
        }
    }
}
"#,
        "[i18n]\ncanonical = 'en.ftl'\n",
    );
    fs.insert_text("en.ftl", "ready = Ready, { $target }!\n");
    let bundle = load(compile(&fs));
    let prompts = Prompts::default();
    let mut store = DataStore::new();
    store.set_localizer(Some(Box::new(prompts.clone())));
    let mut scene = Scene::new(
        &bundle,
        store,
        BundleMountOptions {
            actions: &["observed", "accept"],
            ..Default::default()
        },
    );
    let root = scene.mount.root();
    let trigger = scene.tree.find_by_key(root, "trigger").unwrap();
    assert_eq!(scene.store.evaluation_faults(), Default::default());
    for (size, white, contrast, reduced, step) in [
        ([640.0, 480.0], 1.25, false, true, 17),
        ([800.0, 360.0], 1.75, true, false, 5),
    ] {
        let mut env = SurfaceEnvironment::new(ViewportMetrics::new(size), 96.0, 1.0);
        env.sdr_white_scale = white;
        env.high_contrast = contrast;
        scene.tree.set_reduced_motion(reduced);
        scene.store.set_surface_environment(&scene.tree, root, env);
        scene.flush();
        let before = prompts.0.load(std::sync::atomic::Ordering::Relaxed);
        assert!(
            scene
                .tree
                .trigger(trigger, &EventKind::Click, ChangeSource::Programmatic)
        );
        let actions: Vec<_> = scene
            .store
            .publish_frame(&mut scene.tree, [])
            .unwrap()
            .into_actions()
            .collect();
        let [
            UiAction::Trigger {
                action,
                payload: Some(UiValue::Object(fields)),
                ..
            },
        ] = actions.as_slice()
        else {
            panic!("expected one action from the component event, got {actions:?}");
        };
        assert_eq!(
            scene.store.action_interner().resolve(*action),
            Some("observed")
        );
        for (field, expected) in [
            ("step", UiValue::I64(step)),
            ("width", UiValue::F64(f64::from(size[0]))),
            ("height", UiValue::F64(f64::from(size[1]))),
            ("reduced", reduced.into()),
            ("white", UiValue::F64(f64::from(white))),
            ("label", "Ready, Fret!".into()),
        ] {
            assert_eq!(fields.get(field), Some(&expected), "{field}");
        }
        assert_eq!(
            prompts.0.load(std::sync::atomic::Ordering::Relaxed),
            before + 1
        );
        assert_eq!(scene.store.evaluation_faults(), Default::default());
    }
}

#[test]
fn composite_records_and_rich_spans_project_their_named_fields() {
    let mut scene = Scene::from_source(
        r##"@fret(1)
export component Main() {
    col &scope(w: 200px, h: 100px,
        inset: { top: 3px, end: 5px, bottom: 7px, start: 11px },
        split_scope: { ratio: ratio(0.5), min_split: 30px, max_split: 80px },
        border_top: { width: 2px, color: #369, style: .dashed }) {
        row(w: .fill, h: 50px) {
            frame &lead(w: .split_lead, h: 20px)
            frame(w: 1fr, h: 20px)
        }
        rich_text &label(rich([span("hi", color: #f00, font_weight: 650, font_style: .italic)]),
            text_shadow: { y: 5px, color: #369, x: -3px })
    }
}
"##,
    );
    let style = scene.style("scope");
    assert_eq!(
        [
            style.inset.top,
            style.inset.end,
            style.inset.bottom,
            style.inset.start
        ],
        [3.0, 5.0, 7.0, 11.0].map(Length::Px)
    );
    assert_eq!(style.border_width_overrides, [None, None, Some(2.0), None]);
    assert_eq!(
        style.border_color_overrides,
        [None, None, Some(color("#369")), None]
    );
    assert_eq!(style.decoration.unwrap().border_style, BorderStyle::Dashed);
    scene.layout(200.0, 100.0);
    assert_eq!(scene.tree.bounds(scene.node("lead")).unwrap().width, 80.0);
    let label = scene.node("label");
    let Some(NodeKind::RichText(rich)) = scene.tree.kind(label) else {
        panic!("expected retained rich text")
    };
    assert_eq!(rich.text, "hi");
    let [span] = rich.spans.as_slice() else {
        panic!("expected one retained span")
    };
    assert_eq!(span.range, 0..2);
    assert_eq!(span.color, Some(color("#f00")));
    assert_eq!(span.weight, Some(FontWeight::new(650.0)));
    assert_eq!(span.font_style, Some(FontStyle::Italic));

    let mut text = text_cache();
    scene
        .tree
        .layout(LayoutPass::new(ViewportMetrics::new([200.0, 100.0])).with_text(&mut text, 1.0));
    let mut list = DrawList::new();
    extract_draw_list(
        &scene.tree,
        scene.mount.root(),
        &mut text,
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    let shadows: Vec<_> = list
        .commands()
        .iter()
        .filter_map(|cmd| match cmd {
            DrawCmd::GlyphRun { offset, color, .. } if *offset != [0.0, 0.0] => {
                Some((*offset, *color))
            }
            _ => None,
        })
        .collect();
    assert_eq!(shadows, [([-3.0, 5.0], color("#369"))]);
}

#[test]
fn rich_span_letter_spacing_changes_shaped_width() {
    let mut scene = Scene::from_source(
        r#"@fret(1)
export component Main() {
    col(w: 240px, h: 120px) {
        rich_text &plain(rich([span("hello")]), w: .fit)
        rich_text &paragraph(rich([span("hello")]), w: .fit, letter_spacing: 3px)
        rich_text &run(rich([span("hello", letter_spacing: 3px)]), w: .fit)
    }
}
"#,
    );
    let mut text = text_cache();
    scene
        .tree
        .layout(LayoutPass::new(ViewportMetrics::new([240.0, 120.0])).with_text(&mut text, 1.0));
    let [plain, paragraph, run] = ["plain", "paragraph", "run"]
        .map(|name| scene.tree.bounds(scene.node(name)).unwrap().width);
    assert!(plain > 0.0 && paragraph > plain, "{plain} -> {paragraph}");
    assert_eq!(run, paragraph, "span tracking must affect the shaped run");
}

fn rom_bindings_offset(records: &[u8]) -> usize {
    // The record count precedes node headers and their variable reference/payload tails.
    let mut offset = 4;
    for _ in 0..SafeBytes(records).u32_le(0).unwrap() {
        let node = SafeBytes(&records[offset..]);
        let words = usize::from(node.u16_le(2).unwrap()) + usize::from(node.u16_le(18).unwrap());
        offset += 20 + 4 * words;
    }
    offset
}

#[test]
fn pooled_and_dynamic_background_images_share_one_color_space() {
    let (bundle, textures) = image_app(
        r#"@fret(1)
extern readonly tint: Color = "tint"
export component Main() {
    col(w: 48px, h: 96px) {
        frame(size: 48px, bg_image: { src: asset("assets/photo.png"), tint: linear_rgba(0.75, 0.5, 0.25, 0.5) })
        frame(size: 48px, bg_image: { src: asset("assets/photo.png"), tint: tint })
    }
}
"#,
    );
    // The fixture has one TemplateRom owner, whose binding records are 20 bytes each.
    let rom = bundle.section(SectionKind::TemplateRom).unwrap();
    let header = SafeBytes(rom);
    assert_eq!(header.u32_le(0), Some(1));
    let binding_start = 28 + rom_bindings_offset(&rom[28..]);
    let count = header.u32_le(24).unwrap() as usize;
    let pools: Vec<_> = rom[binding_start..][..count * 20]
        .as_chunks::<20>()
        .0
        .iter()
        .filter_map(|binding| {
            (bundle.string(SafeBytes(binding).u32_le(0).unwrap()) == Some("bg_image"))
                .then_some(binding[13])
        })
        .collect();
    assert_eq!(
        pools,
        [4, 0],
        "expected one pooled binding and one VM binding"
    );

    let mut store = DataStore::new();
    let tint = store.path("tint");
    let first = Color::from_linear(0.75, 0.5, 0.25, 0.5);
    assert!(store.set(tint, UiValue::Color(first)));
    let mut scene = Scene::new(
        &bundle,
        store,
        BundleMountOptions {
            textures: &textures,
            extern_paths: &[tint],
            ..Default::default()
        },
    );
    scene.layout(48.0, 96.0);
    for dynamic in [first, Color::from_linear(0.25, 0.75, 0.5, 0.25)] {
        let _ = scene.store.set(tint, UiValue::Color(dynamic));
        scene.flush();
        let list = scene.draw();
        let payloads = list.paint_payloads().unwrap();
        let tints: Vec<_> = list
            .commands()
            .iter()
            .filter_map(|command| {
                let DrawCmd::Sprite {
                    paint: Some(paint),
                    texture: TextureId(7),
                    ..
                } = command
                else {
                    return None;
                };
                let image = list.texture_bg_image(*paint)?;
                let [r, g, b, a] = payloads.bg_image(image.index).unwrap().tint_rgba;
                // The DrawList stores premultiplied linear RGBA. Recover the straight ink once.
                Some([r / a, g / a, b / a, a])
            })
            .collect();
        assert_eq!(tints, [first.to_array(), dynamic.to_array()]);
    }
}

#[test]
fn every_anim_prop_drives_keyframes_and_transitions_through_the_bundle() {
    use fret_core::behaviors::MotionProperty as Lane;

    for &property in AnimProp::ALL {
        let (from, to, lane, start, end) = match property {
            AnimProp::Opacity => ("0.25", "0.75", Lane::Opacity, 0.25, 0.75),
            AnimProp::Bg => ("#000", "#fff", Lane::Background, 0.0, 1.0),
            AnimProp::BorderColor => ("#000", "#fff", Lane::BorderColor, 0.0, 1.0),
            AnimProp::Tint => ("#000", "#fff", Lane::Tint, 0.0, 1.0),
            AnimProp::BoxShadow => (
                "{ color: #000, offset_y: 2px, blur: 1px }",
                "{ color: #000, offset_y: 6px, blur: 1px }",
                Lane::ShadowOffsetY,
                2.0,
                6.0,
            ),
            AnimProp::Color => ("#000", "#fff", Lane::TextColor, 0.0, 1.0),
            AnimProp::Transform => (
                "{ x: 2px, y: 4px }",
                "{ x: 10px, y: 12px }",
                Lane::TranslateX,
                2.0,
                10.0,
            ),
            AnimProp::X => ("2px", "10px", Lane::TranslateX, 2.0, 10.0),
            AnimProp::Y => ("4px", "12px", Lane::TranslateY, 4.0, 12.0),
            AnimProp::Rotate => (
                "0deg",
                "90deg",
                Lane::Rotation,
                0.0,
                std::f32::consts::FRAC_PI_2,
            ),
            AnimProp::Scale => ("1.0", "2.0", Lane::ScaleY, 1.0, 2.0),
            AnimProp::ScaleX => ("1.0", "2.0", Lane::ScaleX, 1.0, 2.0),
            AnimProp::ScaleY => ("1.0", "2.0", Lane::ScaleY, 1.0, 2.0),
            AnimProp::Pivot => (
                "(0.25, 0.125)",
                "(0.75, 0.875)",
                Lane::OriginY,
                0.125,
                0.875,
            ),
            AnimProp::OriginX => ("0.25", "0.75", Lane::OriginX, 0.25, 0.75),
            AnimProp::OriginY => ("0.25", "0.75", Lane::OriginY, 0.25, 0.75),
        };
        let prop = property.as_str();
        let bundle = app(&format!(
            r#"@fret(1)
extern readonly changed: Bool = "changed"
keyframes sample {{ from {{ {prop}: {from} }} to {{ {prop}: {to} }} }}
export component Main() {{
    col {{
        frame &animated(size: 20px) @animation(frames: sample, track: "sample", duration: 1s, iterations: 1.5, fill: .forwards, curve: .linear)
        frame &transitioned(size: 20px, {prop}: {from}) @transition(prop: .{prop}, duration: 1s, curve: .linear) {{
            when (changed) {{ {prop}: {to} }}
        }}
    }}
}}
"#
        ));
        let mut store = DataStore::new();
        let changed = store.path("changed");
        assert!(store.set(changed, false.into()));
        let mut scene = Scene::new(
            &bundle,
            store,
            BundleMountOptions {
                extern_paths: &[changed],
                ..Default::default()
            },
        );
        let animated = scene.node("animated");
        let transitioned = scene.node("transitioned");
        let check = |tree: &mut UiTree, node, progress: f32, phase: &str| {
            let expected = start + (end - start) * progress;
            let actual = tree
                .motion_sample(node, lane)
                .expect("retained motion lane")[0];
            assert!(
                (actual - expected).abs() < 1e-5,
                "{prop}, {phase}: {actual} != {expected}"
            );
        };
        assert!(scene.tree.animation_running(animated), "{prop}");
        check(&mut scene.tree, transitioned, 0.0, "resting style");
        assert!(scene.store.set(changed, true.into()));
        scene.flush();
        assert!(scene.tree.tick_animations(0.25), "{prop}");
        check(&mut scene.tree, animated, 0.25, "first cycle");
        check(&mut scene.tree, transitioned, 0.25, "transition");
        assert!(scene.tree.tick_animations(1.0), "{prop}");
        check(&mut scene.tree, animated, 0.25, "fractional cycle");
        check(&mut scene.tree, transitioned, 1.0, "settled transition");
        scene.tree.set_reduced_motion(true);
        assert!(scene.store.set(changed, false.into()));
        scene.flush();
        check(
            &mut scene.tree,
            animated,
            0.5,
            "reduced motion terminal keyframe",
        );
        check(
            &mut scene.tree,
            transitioned,
            0.0,
            "reduced motion transition",
        );
        assert!(!scene.tree.animation_running(animated), "{prop}");
        assert!(!scene.tree.animation_running(transitioned), "{prop}");
    }
}

const MOD_MANIFEST: &str = "\
[package]
name = 'projection_patch'
version = '1.0.0'
role = 'mod'
entry = 'main.fret'
[mod]
target = 'projection_host'
target_version = '>=1.0, <2.0'
";

fn mod_workspace() -> MemoryPackageFs {
    let mut fs = MemoryPackageFs::new();
    for (file, contents) in [
        ("fret.toml", "[workspace]\nmembers = ['host', 'patch']\n"),
        (
            "host/fret.toml",
            "[package]\nname = 'projection_host'\nversion = '1.0.0'\nrole = 'app'\nentry = 'main.fret'\n[exports]\n'.' = 'main.fret'\n",
        ),
        ("patch/fret.toml", MOD_MANIFEST),
        (
            "host/main.fret",
            r#"@fret(1)
export component Main() {
    col {
        frame &card(size: 24px) as export part card: Skin<Layout, Paint, Composite, Typography, Transform, A11y, Hit>
        frame &badge(size: 24px) as export part badge: Skin<Paint>
        icon(path: "M0 0 L8 0 L8 8 Z", size: 24px) as export part vector: Skin<Paint>
    }
}
"#,
        ),
    ] {
        fs.insert_text(file, contents);
    }
    fs
}

#[test]
fn mod_allowlist_and_part_guards_survive_section_0x0e() {
    let mut fs = mod_workspace();
    let allowed = [
        (BuiltinProp::PixelSnap, "true"),
        (BuiltinProp::BorderTopColor, "#f00"),
        (BuiltinProp::Opacity, "0.75"),
        (BuiltinProp::BlendMode, ".multiply"),
        (BuiltinProp::X, "3px"),
    ];
    let mut source = String::from("@fret(1)\n@mod override Main {\n    part card {\n");
    for (prop, value) in allowed {
        assert!(prop.is_mod_allowed(), "{prop:?}");
        writeln!(source, "        {}: {value}", prop.as_str()).unwrap();
    }
    source.push_str("        when .hover { pixel_snap: false; border_top_color: #0f0 }\n    }\n    part badge { opacity: 0.5 }\n}\n");
    fs.insert_text("patch/main.fret", source);
    let options = CompileOptions {
        pack_mod: true,
        ..Default::default()
    };
    let host = load(compile_package(&fs, "host", None, &options));
    let output = compile_package(&fs, "patch", None, &options);
    let bytes = output
        .fretpak
        .unwrap_or_else(|| panic!("{:#?}", output.diagnostics));
    let archive = ModArchive::from_fretpak(&bytes, &options.mount_profile).unwrap();
    let section = archive.bundle().section(SectionKind::ModOverrides).unwrap();
    assert_eq!(SafeBytes(section).u32_le(0), Some(2), "two part records");
    let mut offset = 16;
    for (part, guards) in [("badge", 0), ("card", 1)] {
        let record = SafeBytes(&section[offset..]);
        assert_eq!(record.u64_le(0), Some(blake3_64(b"Main")));
        assert_eq!(record.u64_le(8), Some(blake3_64(part.as_bytes())));
        assert_eq!(record.u32_le(20), Some(guards), "{part} guard count");
        assert_eq!(record.u32_le(28), Some(0), "{part} has no tracks");
        if guards == 1 {
            assert_eq!(
                record.u16_le(32).map(u32::from),
                Some(PseudoState::HOVERED.bits())
            );
            assert_eq!(record.u16_le(34), Some(0));
        }
        offset += 32 + 8 * guards as usize;
        offset += rom_bindings_offset(&section[offset..]);
        offset += 20 * record.u32_le(24).unwrap() as usize;
    }
    assert_eq!(offset, section.len());

    let mut scene = Scene::new(
        &host,
        DataStore::new(),
        BundleMountOptions {
            package: Some("projection_host"),
            ..Default::default()
        },
    );
    let admitted = scene
        .mount
        .mount_mod(&archive, &mut scene.tree, &mut scene.store)
        .unwrap();
    assert_eq!(admitted.stale_parts, 0);
    let card = scene.node("card");
    for (hover, edge) in [(false, "#f00"), (true, "#0f0"), (false, "#f00")] {
        scene
            .tree
            .set_pseudo_state(card, PseudoState::HOVERED, hover);
        scene.flush();
        let style = scene.style("card");
        assert_eq!(style.pixel_snap, Some(!hover));
        assert_eq!(style.border_color_overrides[2], Some(color(edge)));
        assert_eq!(style.opacity, 0.75);
        assert_eq!(style.blend_mode, BlendMode::Multiply);
        assert_eq!(
            scene
                .tree
                .motion_sample(card, fret_core::behaviors::MotionProperty::TranslateX)
                .unwrap()[0],
            3.0
        );
        assert_eq!(scene.style("badge").opacity, 0.5);
        assert_eq!(scene.style("badge").pixel_snap, None);
    }
}

fn mod_property_value(prop: BuiltinProp) -> String {
    use BuiltinProp::*;

    if let Some((_, cases)) = BUILTIN_PROPERTY_KEYWORDS
        .iter()
        .find(|&&(name, _)| name == prop.as_str())
    {
        return format!(".{}", cases[0]);
    }
    match prop {
        Bg | Tint | BorderColor | BorderStartColor | BorderEndColor | BorderLeftColor
        | BorderRightColor | BorderTopColor | BorderBottomColor | Fill | Color | CaretColor
        | SelectionColor | PlaceholderColor => "#369",
        BgImage => r#"{ src: asset("assets/photo.png") }"#,
        Outline | TextOutline => "{ width: 1px, color: #369 }",
        PixelSnap | Visible | MirrorRtl => "true",
        Radius | RadiusTopStart | RadiusTopEnd | RadiusBottomStart | RadiusBottomEnd
        | StrokeWidth | BackdropBlur | LetterSpacing | X | Y => "2px",
        Opacity | BackdropSaturation | VisibleRatio | Scale | ScaleX | ScaleY | OriginX
        | OriginY => "0.75",
        BoxShadow => "{ color: #000, offset_y: 2px, blur: 1px }",
        ClipPath => "[(0px, 0px), (20px, 0px), (0px, 20px)]",
        ColorMatrix | Filter | TextEffect => "null",
        FontFamily => r#""Inter""#,
        FontSize => "16px",
        FontWeight => "600",
        LineHeight => "1.5x",
        Lang => r#""en""#,
        TextStyle => "{ font_size: 16px }",
        MaxLines | VisibleChars => "2",
        TextShadow => "{ color: #369, x: -3px, y: 5px }",
        Transform => "{ x: 2px }",
        Rotate => "10deg",
        Pivot => "(0.25, 0.75)",
        W => "12px",
        BorderTopWidth => "2px",
        A11yLabel | TestId => r#""Forbidden""#,
        _ if !prop.is_mod_allowed() => "null",
        _ => panic!("missing Mod fixture value for {prop:?}"),
    }
    .into()
}

#[test]
fn mod_compiler_admission_matches_the_builtin_property_allowlist() {
    let options = CompileOptions::default();
    let mut mismatches = Vec::new();
    for &prop in BuiltinProp::ALL {
        let mut fs = mod_workspace();
        if prop == BuiltinProp::BgImage {
            fs.insert_text(
                "patch/fret.toml",
                format!("{MOD_MANIFEST}\n[assets]\ninclude = ['{IMAGE}']\n"),
            );
            fs.insert_bytes(format!("patch/{IMAGE}"), image_header());
        } else if prop == BuiltinProp::FontFamily {
            fs.insert_text(
                "patch/fret.toml",
                format!("{MOD_MANIFEST}\n[fonts.families]\nInter = {{ files = ['Inter.ttf'] }}\n"),
            );
            fs.insert_bytes("patch/Inter.ttf", FONT.to_vec());
        }
        let part = match prop {
            BuiltinProp::Fill
            | BuiltinProp::StrokeWidth
            | BuiltinProp::FillRule
            | BuiltinProp::StrokeLinecap
            | BuiltinProp::StrokeLinejoin => "vector",
            _ => "card",
        };
        fs.insert_text(
            "patch/main.fret",
            format!(
                "@fret(1)\n@mod override Main {{ part {part} {{ {}: {} }} }}\n",
                prop.as_str(),
                mod_property_value(prop)
            ),
        );
        let result = compile_package(&fs, "patch", None, &options);
        let errors: Vec<_> = result
            .diagnostics
            .into_iter()
            .filter(|issue| issue.severity == Severity::Error)
            .collect();
        let matched = if prop.is_mod_allowed() {
            result.fretb.is_some() && errors.is_empty()
        } else {
            result.fretb.is_none() && errors.iter().any(|issue| issue.code == "E412")
        };
        if !matched {
            mismatches.push((prop, errors));
        }
    }
    assert!(mismatches.is_empty(), "{mismatches:#?}");
}

#[test]
fn mixed_unit_calc_uses_parent_viewport_and_root_font_bases() {
    let mut scene = Scene::from_source(
        r#"@fret(1)
export component Main() {
    col(w: 50vw, h: 100px) {
        frame &relative(w: 100% - 16px, h: 20px)
        frame &surface(w: 50vw + 2rem, h: 20px)
    }
}
"#,
    );
    for name in ["relative", "surface"] {
        assert!(
            matches!(scene.style(name).w, Some(AxisSizing::Calc(Length::Calc(_)))),
            "{name}"
        );
    }
    for (viewport, root_font, expected) in
        [(400.0, 16.0, [184.0, 232.0]), (600.0, 20.0, [284.0, 340.0])]
    {
        let mut metrics = ViewportMetrics::new([viewport, 200.0]);
        metrics.root_font_size = root_font;
        scene.tree.layout(LayoutPass::new(metrics));
        assert_eq!(
            ["relative", "surface"].map(|name| scene.tree.bounds(scene.node(name)).unwrap().width),
            expected
        );
    }
}

#[test]
fn size_container_rechecks_both_axes_and_live_themed_thresholds() {
    let bundle = app(r##"@fret(1)
extern readonly roomy: Bool = "roomy"
tokens Responsive { cutoff: Length = 100px }
theme spacious for Responsive { cutoff = 160px }
export component Main() {
    col &host(w: 100vw, h: 100vh) @container(axis: .size) {
        col @theme(apply: roomy ? spacious : Responsive) {
            frame &child(w: 32px, h: 20px, bg: #000) {
                when container.w >= $Responsive.cutoff && (container.h >= 80px || container.w > 180px) {
                    w: 72px
                    bg: #fff
                    opacity: container.h / 200px
                }
            }
        }
    }
}
"##);
    let mut store = DataStore::new();
    let roomy = store.path("roomy");
    assert!(store.set(roomy, false.into()));
    let mut scene = Scene::new(
        &bundle,
        store,
        BundleMountOptions {
            extern_paths: &[roomy],
            ..Default::default()
        },
    );
    let child = scene.node("child");
    for (width, height, theme, active) in [
        (120.0, 100.0, false, true),
        (120.0, 60.0, false, false),
        (200.0, 60.0, false, true),
        (120.0, 100.0, true, false),
        (120.0, 100.0, false, true),
    ] {
        let _ = scene.store.set(roomy, theme.into());
        scene.flush();
        scene.layout(width, height);
        scene.flush();
        scene.layout(width, height);
        assert_eq!(scene.node("child"), child);
        let style = scene.style("child");
        let expected = if active {
            (72.0, Color::WHITE, height / 200.0)
        } else {
            (32.0, Color::BLACK, 1.0)
        };
        assert_eq!(
            (
                scene.tree.bounds(child).unwrap().width,
                style.background,
                style.opacity
            ),
            expected,
            "{width}x{height}, spacious={theme}"
        );
    }
}
