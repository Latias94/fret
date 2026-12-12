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
