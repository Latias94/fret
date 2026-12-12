#![cfg(feature = "source")]
#![forbid(unsafe_code)]

use fret_compiler::{CompileOptions, MemoryPackageFs};
use fret_core::{
    FocusMode, NodeKind, UiTree,
    input::HapticKind,
    layout::{LayoutPass, Length, ViewportMetrics},
    paint::PaintCache,
    semantics::SemanticsRole,
    text::TextLayoutCache,
};
use fret_data::{
    DataStore, UiValue,
    frame::{SurfaceFrame, SurfaceFrameInput},
    runtime::{BundleMountOptions, FretBundle},
};
use fret_render::{DrawList, TextureFit, TextureId, UvRect};

fn module(source: &str) -> FretBundle {
    FretBundle::compile_single_module(source).unwrap_or_else(|error| panic!("{error:#?}"))
}

fn package(source: &str, assets: &[(&str, Vec<u8>)]) -> FretBundle {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text(
        "fret.toml",
        "[package]\nname = 'wave_style'\nversion = '1.0.0'\nrole = 'app'\nentry = 'main.fret'\n[assets]\ninclude = ['assets/*']\n",
    );
    fs.insert_text("main.fret", source);
    for (path, bytes) in assets {
        fs.insert_bytes(*path, bytes.clone());
    }
    FretBundle::compile_package(&fs, "", None, &CompileOptions::default())
        .unwrap_or_else(|error| panic!("{error:#?}"))
}

fn relabel_properties(source: &str, renames: &[(&str, &str)]) -> FretBundle {
    use fret_loader::{DOMAIN_CONTENT, MountProfile, SafeBytes, SectionKind, blake3_128_domain};

    let mut fs = MemoryPackageFs::new();
    fs.insert_text(
        "fret.toml",
        "[package]\nname = 'projection_fixture'\nversion = '1.0.0'\nrole = 'app'\nentry = 'main.fret'\n",
    );
    fs.insert_text("main.fret", source);
    let output = fret_compiler::compile_package(&fs, "", None, &CompileOptions::default());
    let mut bytes = output
        .fretb
        .unwrap_or_else(|| panic!("{:#?}", output.diagnostics));
    let profile = MountProfile::default();
    let original = FretBundle::from_fretb(&bytes, &profile).unwrap();
    let entry = original.section_entry(SectionKind::TemplateRom).unwrap();
    let rom = original.section(SectionKind::TemplateRom).unwrap();
    assert_eq!(SafeBytes(rom).u32_le(0), Some(1));
    let count = SafeBytes(rom).u32_le(24).unwrap() as usize;
    let mut start = 32;
    for _ in 0..SafeBytes(rom).u32_le(28).unwrap() {
        let record = SafeBytes(&rom[start..]);
        let refs = usize::from(record.u16_le(2).unwrap());
        let payload = usize::from(record.u16_le(18).unwrap());
        start += 20 + 4 * (refs + payload);
    }
    let bindings = rom[start..start + count * 20].as_chunks::<20>().0.iter();
    let symbol = |binding: &[u8; 20]| SafeBytes(binding).u32_le(0).unwrap();
    let string_count = original
        .section_entry(SectionKind::StringAndSymPool)
        .unwrap()
        .elem_count;
    for &(from, to) in renames {
        let index = bindings
            .clone()
            .position(|binding| original.string(symbol(binding)) == Some(from))
            .unwrap_or_else(|| panic!("missing fixture binding {from}"));
        let to = (0..string_count)
            .find(|&id| original.string(id) == Some(to))
            .unwrap_or_else(|| panic!("missing fixture symbol {to}"));
        let offset = entry.byte_offset as usize + start + index * 20;
        bytes[offset..offset + 4].copy_from_slice(&to.to_le_bytes());
    }
    let digest = blake3_128_domain(DOMAIN_CONTENT, &bytes[..48], &bytes[64..]);
    bytes[48..64].copy_from_slice(&digest);
    FretBundle::from_fretb(&bytes, &profile).unwrap()
}

#[test]
fn four_sided_insets_use_named_edges() {
    for name in ["inset", "pad", "margin", "hit_slop"] {
        let record = "{ top: 11px, end: 23px, bottom: 37px, start: 41px }";
        let source = format!(
            "@fret(1)\nexport component App() {{\ncol {{\nframe &edges(inset: {record})\nframe({name}: 0px)\n}}\n}}\n"
        );
        // The earlier compiler infers the inset record but requires lengths for the aliases.
        let bundle = if name == "inset" {
            module(&source)
        } else {
            relabel_properties(&source, &[("inset", name)])
        };
        let (mut tree, mut store) = (UiTree::new(), DataStore::new());
        let mount = bundle
            .mount("App", &mut tree, &mut store, BundleMountOptions::default())
            .unwrap();
        let style = tree.style(mount.named_node("edges").unwrap()).unwrap();
        let edges = match name {
            "inset" => style.inset,
            "pad" => style.padding,
            "margin" => style.margin,
            "hit_slop" => style.hit_slop,
            _ => unreachable!(),
        };
        assert_eq!(
            [edges.top, edges.end, edges.bottom, edges.start],
            [11.0, 23.0, 37.0, 41.0].map(Length::Px),
            "{name}"
        );
    }
}

#[test]
fn all_schema_anchors_resolve_in_both_directions() {
    use fret_core::layout::AlignSelf as A;
    use fret_loader::schema::AnchorKeyword as K;
    use std::fmt::Write;

    for (rtl, direction, left, right) in [
        (false, "ltr", A::START, A::END),
        (true, "rtl", A::END, A::START),
    ] {
        let mut source = format!(
            "@fret(1)\nexport component App() {{\n    stack(direction: .{direction}, w: 100px, h: 100px) {{\n"
        );
        for &anchor in K::NAMES {
            writeln!(source, "        frame &anchor_{anchor}(anchor: .{anchor})").unwrap();
        }
        source.push_str("    }\n}\n");
        let (mut tree, mut store) = (UiTree::new(), DataStore::new());
        let mount = module(&source)
            .mount("App", &mut tree, &mut store, BundleMountOptions::default())
            .unwrap();
        assert_eq!(K::NAMES.len(), 18);
        for &anchor in K::NAMES {
            let expected = match K::from_name(anchor).unwrap() {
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
            let node = mount.named_node(&format!("anchor_{anchor}")).unwrap();
            let style = tree.style(node).unwrap();
            assert_eq!(
                (style.justify_self, style.align_self),
                (Some(expected.0), Some(expected.1)),
                "anchor={anchor}, rtl={rtl}",
            );
        }
    }
}

#[test]
fn scroll_view_reveals_keyed_descendants_once_per_request() {
    let bundle = module(
        r#"@fret(1)
extern readonly target: String = "target"
export component App() {
    scroll_view &scroller(axis: .row, w: 100px, h: 40px, ensure_visible_key: target) {
        frame(w: 100px, h: 40px) { frame &first(key: "first", w: 100px, h: 40px) }
        frame(w: 100px, h: 40px)
        frame &last(item_key: "last", w: 100px, h: 40px)
    }
}
"#,
    );
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let target = store.path("target");
    assert!(store.set(target, UiValue::from("last")));
    let mut mount = bundle
        .mount(
            "App",
            &mut tree,
            &mut store,
            BundleMountOptions {
                extern_paths: &[target],
                ..Default::default()
            },
        )
        .unwrap();
    let scroller = mount.named_node("scroller").unwrap();
    assert_eq!(
        tree.style(scroller).unwrap().topology,
        Some(fret_core::layout::ContainerTopology::Row)
    );
    assert_eq!(tree.scroll_axes(scroller), [true, false]);
    tree.layout(LayoutPass::new(ViewportMetrics::new([100.0, 40.0])));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.scroll_offset(scroller), [200.0, 0.0]);
    assert!(store.set(target, UiValue::from("first")));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.scroll_offset(scroller), [0.0, 0.0]);
    assert!(tree.set_scroll_offset(scroller, [50.0, 0.0]));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.scroll_offset(scroller), [50.0, 0.0]);
}

#[test]
fn visual_and_semantic_overrides_clear_skin_values() {
    use fret_core::{
        PseudoState,
        layout::{AlignItems, DisplayMode},
        text::VisibleCharsMode,
    };

    let bundle = relabel_properties(
        r##"@fret(1)
extern readonly clear: Bool = "clear"
skin Defaults {
    visible: false
    cross_stretch: true
    bg: #a04020
    radius_top_start: 6px
    pixel_snap: true
    max_lines: 2
    text_shadow: { color: #000, x: 1px, y: 2px }
    when true { a11y_invalid: true }
}
export component App() {
    col {
        row &row(skin: Defaults, visible: true, cross_stretch: false, test_id: "row-target") {
            when (clear) {
                bg: null
                filter: null
                pixel_snap: null
                aria_invalid: false
                disabled: true
            }
            text &label("Ready", skin: Defaults, max_lines: 2, visible: true, visible_chars_mode: "before-shaping") {
                when (clear) { text_effect: null; text_shadow: null }
            }
        }
    }
}
"##,
        &[("filter", "radius_top_start"), ("text_effect", "max_lines")],
    );
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let clear = store.path("clear");
    assert!(store.set(clear, UiValue::Bool(false)));
    let mut mount = bundle
        .mount(
            "App",
            &mut tree,
            &mut store,
            BundleMountOptions {
                extern_paths: &[clear],
                ..Default::default()
            },
        )
        .unwrap();
    let row = mount.named_node("row").unwrap();
    let label = mount.named_node("label").unwrap();
    let style = tree.style(row).unwrap();
    assert_eq!(style.display_mode, DisplayMode::Auto);
    assert_eq!(style.align_items, AlignItems::START);
    assert_eq!(style.pixel_snap, Some(true));
    assert_eq!(style.logical_corners[0], Some(6.0));
    assert_eq!(
        tree.authored_semantics(row).unwrap().test_id.as_deref(),
        Some("row-target")
    );
    assert!(tree.pseudo_state(row).contains(PseudoState::INVALID));
    assert_eq!(
        tree.text_style(label).unwrap().visible_chars_mode,
        VisibleCharsMode::BeforeShaping
    );
    assert_eq!(
        tree.node_text_leaf_options(label)
            .unwrap()
            .max_lines
            .unwrap()
            .get(),
        2
    );

    assert!(store.set(clear, UiValue::Bool(true)));
    mount.flush(&mut tree, &mut store).unwrap();
    let style = tree.style(row).unwrap();
    assert_eq!(style.background, fret_render::Color::TRANSPARENT);
    assert_eq!(style.logical_corners[0], None);
    assert_eq!(style.pixel_snap, None);
    assert!(!tree.pseudo_state(row).contains(PseudoState::INVALID));
    assert!(tree.pseudo_state(row).contains(PseudoState::DISABLED));
    assert!(tree.node_text_leaf_options(label).is_none());

    assert!(store.set(clear, UiValue::Bool(false)));
    mount.flush(&mut tree, &mut store).unwrap();
    assert!(tree.pseudo_state(row).contains(PseudoState::INVALID));
    assert!(!tree.pseudo_state(row).contains(PseudoState::DISABLED));
}

#[test]
fn authored_focus_semantics_and_border_fields_project_independently() {
    let bundle = module(
        r##"@fret(1)
skin Outline { border: { width: 3dp, color: #f00 } }
export component App() {
    col {
        text &label("Accept")
        text &description("Saves changes")
        button &submit(
            skin: Outline, border: { color: #fff }, border_start: { width: 5px },
            tab_index: 4, autofocus: true, z_index: -7,
            aria_labelledby: &label, aria_describedby: &description,
        )
        button &skipped(focusable: false, tab_index: -1)
        frame &other(focus_mode: .accessibility)
    }
}
"##,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = bundle
        .mount("App", &mut tree, &mut store, BundleMountOptions::default())
        .unwrap();
    let submit = mount.named_node("submit").unwrap();
    let semantics = tree.authored_semantics(submit).unwrap();
    assert_eq!(semantics.role, SemanticsRole::Button);
    assert_eq!(semantics.labelled_by, mount.named_node("label"));
    assert_eq!(semantics.described_by, mount.named_node("description"));
    let style = tree.style(submit).unwrap();
    assert_eq!(style.focus_mode, FocusMode::All);
    assert_eq!(style.tab_index, Some(4));
    assert!(style.autofocus);
    assert_eq!(style.z_index, -7);
    assert_eq!(style.border_width, 3.0);
    assert_eq!(style.border_inline_widths, [Some(5.0), None]);
    assert_eq!(style.border_color, fret_render::Color::WHITE);

    let skipped = tree.style(mount.named_node("skipped").unwrap()).unwrap();
    assert_eq!(skipped.focus_mode, FocusMode::None);
    assert_eq!(skipped.tab_index, Some(-1));
    let other = tree.style(mount.named_node("other").unwrap()).unwrap();
    assert_eq!(other.focus_mode, FocusMode::Accessibility);
}

#[test]
fn reactive_string_key_updates_the_same_retained_child() {
    let bundle = module(
        r#"@fret(1)
extern readonly host_name: String = "host_name"
export component App() {
    frame { text &child("Name", key: host_name) }
}
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let name = store.path("host_name");
    assert!(store.set(name, UiValue::from("original")));
    let mut mount = bundle
        .mount(
            "App",
            &mut tree,
            &mut store,
            BundleMountOptions {
                extern_paths: &[name],
                ..Default::default()
            },
        )
        .unwrap();
    let child = mount.named_node("child").unwrap();
    assert_eq!(tree.find_by_key(mount.root(), "original"), Some(child));

    assert!(store.set(name, UiValue::from("renamed")));
    mount.flush(&mut tree, &mut store).unwrap();

    assert_eq!(mount.named_node("child"), Some(child));
    assert_eq!(tree.find_by_key(mount.root(), "renamed"), Some(child));
    assert_eq!(tree.find_by_key(mount.root(), "original"), None);
}

#[test]
fn skin_list_distinguishes_scalar_refs_calls_and_null_choices() {
    let bundle = module(
        r##"@fret(1)
skin Paint { bg: #f00 }
skin Width { w: 70px }
skin Select(flag: Bool? = true) {
    when flag == null { opacity: 0.25 }
    when flag ?? false { opacity: 0.5 }
}
export component App() {
    col {
        frame &absent(skin: [Paint, null, Width])
        frame &explicit(skin: [Paint, Select(flag: null), Width])
        frame &defaulted(skin: [Paint, Select, Width])
        frame &nullable_call(skin: true ? Select(flag: null) : null)
    }
}
"##,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mount = bundle
        .mount("App", &mut tree, &mut store, BundleMountOptions::default())
        .unwrap();
    use fret_core::layout::AxisSizing;
    for (handle, opacity) in [("absent", 1.0), ("explicit", 0.25), ("defaulted", 0.5)] {
        let style = tree.style(mount.named_node(handle).unwrap()).unwrap();
        assert_eq!(
            style.background,
            fret_render::Color::from_linear(1.0, 0.0, 0.0, 1.0)
        );
        assert_eq!(style.w, Some(AxisSizing::Fixed(Length::Px(70.0))));
        assert_eq!(style.opacity, opacity, "{handle}");
    }
    let call = tree
        .style(mount.named_node("nullable_call").unwrap())
        .unwrap();
    assert_eq!(call.opacity, 0.25);
}

#[test]
fn skin_list_ternary_keeps_each_selected_skins_parameter_slots() {
    let bundle = module(
        r#"@fret(1)
extern readonly flag: Bool
skin SkinA(a: Bool) { when a { opacity: 0.25 } }
skin SkinB(b: Bool?) { when b ?? false { opacity: 0.75 } }
export component App() { frame &target(skin: [flag ? SkinA(a: true) : SkinB(b: true)]) }
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let flag = store.path("flag");
    assert!(store.set(flag, true.into()));
    let mut mount = bundle
        .mount(
            "App",
            &mut tree,
            &mut store,
            BundleMountOptions {
                extern_paths: &[flag],
                ..Default::default()
            },
        )
        .unwrap();
    let target = mount.named_node("target").unwrap();
    assert_eq!(tree.style(target).unwrap().opacity, 0.25);
    assert!(store.set(flag, false.into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.style(target).unwrap().opacity, 0.75);
}

#[test]
fn null_child_key_releases_the_old_selector_without_replacing_the_node() {
    let bundle = module(
        r#"@fret(1)
extern readonly label: String?
export component App() { col { frame &child(key: label) } }
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let label = store.path("label");
    assert!(store.set(label, "old".into()));
    let mut mount = bundle
        .mount(
            "App",
            &mut tree,
            &mut store,
            BundleMountOptions {
                extern_paths: &[label],
                ..Default::default()
            },
        )
        .unwrap();
    let child = mount.named_node("child").unwrap();
    let occupant = tree.occupant_id(child).unwrap();
    assert_eq!(tree.find_by_key(mount.root(), "old"), Some(child));
    assert!(store.set(label, UiValue::Null));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.key(child), None);
    assert_eq!(tree.find_by_key(mount.root(), "old"), None);
    assert!(occupant.is_live_in(&tree));
    assert!(store.set(label, "new".into()));
    mount.flush(&mut tree, &mut store).unwrap();
    assert_eq!(tree.find_by_key(mount.root(), "new"), Some(child));
}

#[test]
fn authored_progress_range_and_value_text_project_to_tree_semantics() {
    let bundle = module(
        r#"@fret(1)
extern readonly progress: Number
export component App() {
    frame &meter(role: .progressbar, aria_valuemin: 5, aria_valuemax: 50,
                 aria_valuenow: progress, aria_valuetext: "Working")
}
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let progress = store.path("progress");
    assert!(store.set(progress, 12.0.into()));
    let mut mount = bundle
        .mount(
            "App",
            &mut tree,
            &mut store,
            BundleMountOptions {
                extern_paths: &[progress],
                ..Default::default()
            },
        )
        .unwrap();
    let node = mount.named_node("meter").unwrap();
    for expected in [12.0, 24.0] {
        let semantic = tree.authored_semantics(node).unwrap();
        let range = semantic.numeric.unwrap();
        assert_eq!(semantic.role, SemanticsRole::ProgressIndicator);
        assert_eq!((range.min, range.value, range.max), (5.0, expected, 50.0));
        assert_eq!(
            semantic.properties.as_ref().unwrap().valuetext.as_deref(),
            Some("Working")
        );
        if expected == 12.0 {
            assert!(store.set(progress, 24.0.into()));
            mount.flush(&mut tree, &mut store).unwrap();
        }
    }
}

#[test]
fn authored_viewport_keeps_its_kind_and_resolves_the_image_by_digest() {
    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    png.extend_from_slice(&80u32.to_be_bytes());
    png.extend_from_slice(&40u32.to_be_bytes());
    let bundle = package(
        r#"@fret(1)
export component App() {
    viewport &scene(
        texture: asset("assets/view.png"), uv: (0.25, 0.0, 1.0, 0.75),
        fit: .fill, interactive: true, stretch_shrink: 2.0, w: 80px, h: 40px,
    )
}
"#,
        &[("assets/view.png", png)],
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let textures = [(bundle.asset(0).unwrap().digest, TextureId(17))];
    let mount = bundle
        .mount(
            "App",
            &mut tree,
            &mut store,
            BundleMountOptions {
                textures: &textures,
                ..Default::default()
            },
        )
        .unwrap();
    let scene = mount.named_node("scene").unwrap();
    assert_eq!(
        tree.kind(scene),
        Some(&NodeKind::Viewport {
            texture: Some(TextureId(17)),
            uv: UvRect {
                u0: 0.25,
                v0: 0.0,
                u1: 1.0,
                v1: 0.75
            },
            interactive: true,
            fit: TextureFit::Fill,
        }),
    );
    tree.layout(LayoutPass::new(ViewportMetrics::new([80.0, 40.0])));
    assert_eq!(tree.viewport_target_size(scene), Some([40.0, 20.0]));
}

#[test]
fn static_calc_resolves_against_parent_and_reprojects_without_heap_allocation() {
    let bundle = module(
        r#"@fret(1)
extern readonly parent_width: Length = "parent_width"
extern readonly faded: Bool = "faded"
export component App() {
    frame &parent(w: parent_width, h: 40px) {
        frame &child(w: 100% - 16dp, h: 20px) {
            when (faded) { opacity: 0.5 }
        }
    }
}
"#,
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let parent = store.path("parent_width");
    let faded = store.path("faded");
    assert!(store.set(parent, UiValue::Length(Length::Px(120.0))));
    assert!(store.set(faded, UiValue::Bool(false)));
    let mut mount = bundle
        .mount(
            "App",
            &mut tree,
            &mut store,
            BundleMountOptions {
                extern_paths: &[parent, faded],
                ..Default::default()
            },
        )
        .unwrap();
    let viewport = ViewportMetrics::new([360.0, 120.0]);
    let child = mount.named_node("child").unwrap();
    tree.layout(LayoutPass::new(viewport));
    assert_eq!(tree.bounds(child).unwrap().width, 104.0);
    assert!(store.set(parent, UiValue::Length(Length::Px(180.0))));
    mount.flush(&mut tree, &mut store).unwrap();
    tree.layout(LayoutPass::new(viewport));
    assert_eq!(tree.bounds(child).unwrap().width, 164.0);
    for fade in [true, false, true] {
        assert!(store.set(faded, UiValue::Bool(fade)));
        mount.flush(&mut tree, &mut store).unwrap();
    }
    assert!(store.set(faded, UiValue::Bool(false)));
    let allocations = allocation_counter::measure(|| mount.flush(&mut tree, &mut store).unwrap());
    assert_eq!(allocations.count_total, 0, "{allocations:?}");
    assert_eq!(tree.style(child).unwrap().opacity, 1.0);
}

#[test]
fn choreography_cue_preserves_optional_haptic_and_parameter() {
    let mut wave = b"RIFF\x26\0\0\0WAVEfmt \x10\0\0\0\x01\0\x01\0\x40\x1f\0\0\x80\x3e\0\0\x02\0\x10\0data\x02\0\0\0\0\0".to_vec();
    let with_param = wave.clone();
    wave[44] = 1;
    let bundle = package(
        r#"@fret(1)
extern readonly ready: Bool = "ready"
export component App() {
    choreography feedback(ready) {
        from false -> true {
            cue("assets/first.wav", param: 0.75, haptic: .heavy)
            cue("assets/second.wav") at 10ms
        }
    }
    frame(w: 80px, h: 40px)
}
"#,
        &[
            ("assets/first.wav", with_param),
            ("assets/second.wav", wave),
        ],
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    tree.set_cue_capacity(4);
    let ready = store.path("ready");
    assert!(store.set(ready, UiValue::Bool(false)));
    let mut mount = bundle
        .mount(
            "App",
            &mut tree,
            &mut store,
            BundleMountOptions {
                extern_paths: &[ready],
                ..Default::default()
            },
        )
        .unwrap();
    assert!(store.set(ready, UiValue::Bool(true)));
    mount.flush(&mut tree, &mut store).unwrap();
    let input = SurfaceFrameInput::new(mount.root(), ViewportMetrics::new([80.0, 40.0]), 1.0, 0.02);
    SurfaceFrame {
        tree: &mut tree,
        store: &mut store,
        text: &mut TextLayoutCache::new(),
        paint_cache: &mut PaintCache::new(),
        draw_list: &mut DrawList::new(),
    }
    .finish(input, |input, tree, text| {
        input.layout(tree, text);
        None
    });
    let [first, second] = tree
        .drain_cues()
        .collect::<Vec<_>>()
        .try_into()
        .ok()
        .unwrap();
    assert_eq!(first.haptic, HapticKind::Heavy);
    assert_eq!(first.param, Some(0.75));
    assert_eq!(first.subframe_offset_s, 0.0);
    assert_eq!(second.haptic, HapticKind::None);
    assert_eq!(second.param, None);
    assert!((second.subframe_offset_s - 0.01).abs() < 1e-6);
}

#[test]
fn nine_slice_bg_image_and_flow_nowrap_project_cleanly() {
    use fret_render::{AxisStretchMode, DrawCmd, NineSliceInsets};

    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    png.extend_from_slice(&32u32.to_be_bytes());
    png.extend_from_slice(&32u32.to_be_bytes());
    let bundle = package(
        r#"@fret(1)
extern readonly insets: (Length, Length, Length, Length) = "frame.insets"

export component App() {
    col(w: 200px, h: 120px) {
        nine_slice &frame_sprite(
            w: 120px,
            h: 40px,
            texture: asset("assets/frame.png"),
            nine_slice: insets,
            nine_slice_x: .tile,
            nine_slice_y: .tile,
            omit_center: true,
        )
        frame &decorated(
            w: 120px,
            h: 40px,
            color_matrix: "saturate(0.25)",
            backdrop_saturation: 0.4,
            bg_image: {
                src: asset("assets/frame.png"),
                slice: { top: 4px, bottom: 4px, start: 6px, end: 6px },
                repeat: .both,
                tint: #ffffff,
            },
        )
        flow &line(w: 100px, h: 40px, dir: .row, wrap: false) {
            frame &left(key: 42u64, w: 80px, h: 20px)
            frame &right(w: 80px, h: 20px)
        }
    }
}
"#,
        &[("assets/frame.png", png)],
    );
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let insets = store.path("frame.insets");
    assert!(store.set(
        insets,
        UiValue::List(vec![UiValue::Length(Length::Px(7.0)); 4].into()),
    ));
    let texture = TextureId(29);
    let textures = [(bundle.asset(0).unwrap().digest, texture)];
    let mount = bundle
        .mount(
            "App",
            &mut tree,
            &mut store,
            BundleMountOptions {
                extern_paths: &[insets],
                textures: &textures,
                ..Default::default()
            },
        )
        .unwrap();
    let sprite = mount.named_node("frame_sprite").unwrap();
    assert_eq!(
        tree.kind(sprite),
        Some(&NodeKind::Sprite {
            texture,
            uv: UvRect::FULL,
            nine_slice: Some(NineSliceInsets::all(7.0)),
        })
    );
    let style = tree.nine_slice_style(sprite);
    assert!(style.omit_center);
    assert_eq!(style.horizontal_stretch, AxisStretchMode::Tile);
    assert_eq!(style.vertical_stretch, AxisStretchMode::Tile);

    let mut list = DrawList::new();
    let mut text = TextLayoutCache::new();
    let mut cache = PaintCache::new();
    let input =
        SurfaceFrameInput::new(mount.root(), ViewportMetrics::new([200.0, 120.0]), 1.0, 0.0);
    SurfaceFrame {
        tree: &mut tree,
        store: &mut store,
        text: &mut text,
        paint_cache: &mut cache,
        draw_list: &mut list,
    }
    .finish(input, |input, tree, text| {
        input.layout(tree, text);
        None
    });

    assert!(list.commands().iter().any(|cmd| match cmd {
        DrawCmd::Sprite {
            texture: id,
            paint: Some(paint_id),
            ..
        } if *id == texture => list.texture_paint(*paint_id).is_some_and(|paint| {
            paint.nine_slice == Some(NineSliceInsets::all(7.0))
                && paint.nine_slice_style.omit_center
                && paint.nine_slice_style.horizontal_stretch == AxisStretchMode::Tile
                && paint.nine_slice_style.vertical_stretch == AxisStretchMode::Tile
        }),
        _ => false,
    }));
    assert!(list.commands().iter().any(|cmd| match cmd {
        DrawCmd::Sprite {
            texture: id,
            paint: Some(paint_id),
            ..
        } if *id == texture => list.texture_bg_image(*paint_id).is_some(),
        _ => false,
    }));
    let decorated = mount.named_node("decorated").unwrap();
    assert_eq!(
        tree.color_matrix(decorated),
        Some(&fret_render::ColorMatrix::saturate(0.25))
    );
    assert_eq!(tree.backdrop_saturation(decorated), 0.4);
    assert_eq!(
        tree.key(mount.named_node("left").unwrap()),
        Some(fret_core::value::NodeKey::Unsigned(42).encode().as_str())
    );
    let left = tree.bounds(mount.named_node("left").unwrap()).unwrap();
    let right = tree.bounds(mount.named_node("right").unwrap()).unwrap();
    assert_eq!(left.y, right.y, "flow(wrap: false) must not wrap children");
}

#[test]
fn border_colors_resolve_physical_and_logical_precedence() {
    use fret_render::{BorderStyle, Color, DrawCmd};

    let bundle = module(
        r##"@fret(1)
skin Physical {
    border_left_color: #f00
    border_right_color: #0f0
}
skin Logical {
    border_start: { color: #00f, width: 2px }
    border_end: { color: #ff0, width: 3px }
}
export component App() {
    col(w: 60px, h: 120px) {
        frame &logical(direction: .rtl, size: 40px, skin: Physical, border_width: 1px,
            border_start_color: #00f, border_end_color: #ff0,
            border_top_color: #f0f, border_bottom_color: #0ff, border_style: .dashed)
        frame &physical(size: 40px, skin: Logical,
            border_left_color: #f00, border_right_color: #0f0,
            border_top: { color: #0ff, width: 4px }, border_bottom: { color: #f0f, width: 5px })
    }
}
"##,
    );
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let mount = bundle
        .mount("App", &mut tree, &mut store, BundleMountOptions::default())
        .unwrap();
    let color = |hex| Color::from_hex(hex).unwrap();
    let logical = tree.style(mount.named_node("logical").unwrap()).unwrap();
    assert_eq!(
        logical.border_inline_colors,
        [Some(color("#00f")), Some(color("#ff0"))]
    );
    assert_eq!(
        logical.border_color_overrides,
        ["#f00", "#0f0", "#f0f", "#0ff"].map(|hex| Some(color(hex)))
    );
    assert_eq!(
        logical.decoration.unwrap().border_style,
        BorderStyle::Dashed
    );
    let physical = tree.style(mount.named_node("physical").unwrap()).unwrap();
    assert_eq!(physical.border_inline_widths, [Some(2.0), Some(3.0)]);
    assert_eq!(
        physical.border_width_overrides,
        [None, None, Some(4.0), Some(5.0)]
    );

    tree.layout(LayoutPass::new(ViewportMetrics::new([60.0, 120.0])));
    let draw = draw(&tree, mount.root());
    let borders: Vec<_> = draw
        .commands()
        .iter()
        .filter_map(|command| {
            let DrawCmd::SdfQuad {
                paint: Some(paint), ..
            } = command
            else {
                return None;
            };
            draw.decoration(draw.quad_paint(*paint)?.decoration?)?
                .border_colors
        })
        .map(|colors| colors.to_array())
        .collect();
    assert_eq!(
        borders,
        [
            ["#ff0", "#00f", "#f0f", "#0ff"].map(color),
            ["#f00", "#0f0", "#0ff", "#f0f"].map(color),
        ]
    );
}

fn draw(tree: &UiTree, root: fret_core::NodeId) -> DrawList {
    let mut list = DrawList::new();
    fret_core::paint::extract_draw_list(
        tree,
        root,
        &mut TextLayoutCache::new(),
        &mut PaintCache::new(),
        1.0,
        &mut list,
    );
    list
}

#[test]
fn pooled_background_tints_match_dynamic_tints_and_scale_down_reaches_media() {
    use fret_render::{Color, DrawCmd, TextureSampling};

    let mut png = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR".to_vec();
    png.extend_from_slice(&32u32.to_be_bytes());
    png.extend_from_slice(&16u32.to_be_bytes());
    let bundle = package(
        r##"@fret(1)
tokens Ink { glass: Color = #c0408080 }
extern readonly dynamic_tint: Color = "tint"
export component App() {
    col(w: 80px, h: 240px) {
        frame(size: 32px, bg_image: { src: asset("assets/photo.png"), tint: #c0408080 })
        frame(size: 32px, bg_image: { src: asset("assets/photo.png"), tint: $Ink.glass })
        frame(size: 32px, bg_image: { src: asset("assets/photo.png"), tint: dynamic_tint })
        sprite &sprite(texture: asset("assets/photo.png"), size: 40px, fit: .scale_down, sampling: .nearest)
        image &image(asset("assets/photo.png"), size: 40px, fit: .scale_down, sampling: .linear)
        viewport &viewport(texture: asset("assets/photo.png"), size: 40px, fit: .scale_down)
    }
}
"##,
        &[("assets/photo.png", png)],
    );
    let pool = bundle
        .section(fret_loader::SectionKind::InkAndGradient)
        .unwrap();
    assert_eq!(
        fret_loader::SafeBytes(pool).u32_le(8),
        Some(2),
        "test must exercise both pooled tint sources"
    );
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let tint = Color::from_hex("#c0408080").unwrap();
    let path = store.path("tint");
    assert!(store.set(path, UiValue::Color(tint)));
    let textures = [(bundle.asset(0).unwrap().digest, TextureId(7))];
    let mount = bundle
        .mount(
            "App",
            &mut tree,
            &mut store,
            BundleMountOptions {
                extern_paths: &[path],
                textures: &textures,
                ..Default::default()
            },
        )
        .unwrap();
    assert_eq!(
        tree.texture_sampling(mount.named_node("sprite").unwrap()),
        TextureSampling::Nearest
    );
    assert_eq!(
        tree.texture_sampling(mount.named_node("image").unwrap()),
        TextureSampling::Linear
    );
    for name in ["sprite", "image"] {
        assert_eq!(
            tree.sprite_fit(mount.named_node(name).unwrap()),
            TextureFit::ScaleDown
        );
    }
    assert!(matches!(
        tree.kind(mount.named_node("viewport").unwrap()),
        Some(NodeKind::Viewport {
            fit: TextureFit::ScaleDown,
            ..
        })
    ));

    tree.layout(LayoutPass::new(ViewportMetrics::new([80.0, 240.0])));
    let list = draw(&tree, mount.root());
    let payloads = list.paint_payloads().unwrap();
    let mut tints = Vec::new();
    let mut fits = Vec::new();
    for command in list.commands() {
        if let DrawCmd::Sprite {
            paint: Some(paint), ..
        } = command
        {
            if let Some(bg) = list.texture_bg_image(*paint) {
                tints.push(payloads.bg_image(bg.index).unwrap().tint_rgba);
            } else {
                fits.push(list.texture_fit(*paint).unwrap());
            }
        }
    }
    assert_eq!(tints.len(), 3);
    let expected = fret_render::premultiply_linear_rgba(tint.to_array());
    for actual in tints {
        for (actual, expected) in actual.into_iter().zip(expected) {
            assert!((actual - expected).abs() < 1e-6, "{actual} != {expected}");
        }
    }
    assert_eq!(fits, [TextureFit::ScaleDown; 2]);
}

#[test]
fn material_uniforms_pack_ints_ratios_and_numeric_records() {
    use fret_data::{
        parse_blueprint,
        patch::MountOptions,
        runtime::BundleMaterialBinding,
        schema::{UniformDescriptor, UniformType},
    };
    use fret_render::{DrawCmd, MaterialId};

    let program = parse_blueprint(
        r#"@fret(1)
struct Vector { x: Int; y: Ratio; z: Number }
export component App() {
    let vector: Vector = { x: 3, y: 25%, z: 4.5 }
    let turn: Ratio = 50%
    frame(size: 30px) @material("effect", params: { count: 2, turn: turn, vector: vector })
}
"#,
    )
    .unwrap()
    .compile(&[])
    .unwrap();
    let (mut tree, mut store) = (UiTree::new(), DataStore::new());
    let path = store.path("effect");
    assert!(store.set(path, 0.into()));
    let uniforms = [
        ("count", UniformType::Float, 0),
        ("turn", UniformType::Float, 4),
        ("vector", UniformType::Vec3, 16),
    ]
    .map(|(name, kind, offset)| UniformDescriptor {
        name: name.into(),
        kind,
        offset,
        required: true,
        semantic: None,
        default: None,
    });
    let binding = BundleMaterialBinding::new("effect", path, &uniforms).unwrap();
    let id = MaterialId(13);
    let generation = store
        .material_registry_mut()
        .register(id, binding.layout().clone())
        .unwrap();
    assert!(store.set_registered_material(path, id, generation).unwrap());
    let mount = program
        .mount_with_admission(
            &mut tree,
            &mut store,
            "App",
            MountOptions::default().with_materials(vec![binding]),
        )
        .unwrap();
    tree.layout(LayoutPass::new(ViewportMetrics::new([40.0, 40.0])));
    let list = draw(&tree, mount.root());
    let payload = list
        .commands()
        .iter()
        .find_map(|command| match command {
            DrawCmd::CustomMaterial {
                material, payload, ..
            } if *material == id => list.material_payload(*payload),
            _ => None,
        })
        .expect("reflected material reaches the DrawList");
    assert_eq!(payload.len(), 32);
    let lane = |index| f32::from_le_bytes(payload[index..index + 4].try_into().unwrap());
    assert_eq!(
        [lane(0), lane(4), lane(16), lane(20), lane(24)],
        [2.0, 0.5, 3.0, 0.25, 4.5]
    );
}
