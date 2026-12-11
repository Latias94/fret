use std::{fmt::Write, time::Duration};

use fret_core::{NodeKind, UiTree, layout::ViewportMetrics};
use fret_data::{
    DataStore,
    runtime::{BundleMountOptions, FretBundle},
};
use fret_render::{Icon, IconPath, IconStyle, Rect, StrokeLineCap, StrokeLineJoin, TextureId};
use fret_test::{FretTester, golden::CpuGoldenRenderer};
use swash::zeno::{Fill, bounds, validate_svg};

const APP_FONT_SIZES: &[(&str, u16)] = &[
    ("2xs", 11),
    ("xs", 12),
    ("sm", 13),
    ("md", 14),
    ("lg", 16),
    ("xl", 18),
    ("2xl", 20),
    ("3xl", 24),
];
const STUDIO_FONT_SIZES: &[(&str, u16)] = &[("sm", 11), ("md", 12), ("lg", 16)];
const KEYCAPS: [&str; 10] = [
    "key_command",
    "key_option",
    "key_shift",
    "key_control",
    "key_enter",
    "key_backspace",
    "key_escape",
    "key_tab",
    "key_caps_lock",
    "key_space",
];

fn mount(source: String, size: [f32; 2]) -> FretTester {
    let blueprint = crate::package_fixtures::fixture(&source);
    FretTester::mount(blueprint, "Fixture", size.into(), fret_base::CONTROL_TAGS).unwrap()
}

#[test]
fn official_font_tokens_scale_the_painted_component_text() {
    const VIEWPORT: [f32; 2] = [240.0, 768.0];

    for palette in ["light", "dark", "high_contrast"] {
        let mut source = format!(
            r#"@fret(1)

import {{ Button, AppTokens, {palette} }} from "@fret_ui/app/core.fret"
import {{ InspectorSection, StatusBar, StudioTokens, studio_{palette} }} from "@fret_ui/studio"

export component Fixture() {{
    col() @theme(apply: [{palette}, studio_{palette}]) {{
        Button(label: "H")
        InspectorSection(label: "H", expanded: false)
"#
        );
        for (suffix, _) in APP_FONT_SIZES {
            writeln!(
                source,
                r#"        Button(label: "H", h: 54px) {{ override part caption {{ font_size: $AppTokens.font.size_{suffix} }} }}"#
            )
            .unwrap();
        }
        for (suffix, _) in STUDIO_FONT_SIZES {
            writeln!(
                source,
                r#"        StatusBar(label: "H", h: 40px) {{ override part label {{ font_size: $StudioTokens.font.size_{suffix} }} }}"#
            )
            .unwrap();
        }
        source.push_str("    }\n}\n");

        let mut ui = mount(source, VIEWPORT);
        // The first two labels exercise the components' own font.size-md styles.
        let baseline = [14, 12].into_iter().chain(
            APP_FONT_SIZES
                .iter()
                .chain(STUDIO_FONT_SIZES)
                .map(|&(_, px)| px),
        );
        for (root_font_size, scale) in [(16.0, 1), (32.0, 2)] {
            ui.set_viewport(ViewportMetrics {
                root_font_size,
                ..ViewportMetrics::new(VIEWPORT)
            });
            ui.pump(Duration::ZERO).unwrap();

            // Each caption contributes one shaped glyph at 1x raster scale.
            let glyphs = ui.draw_list().glyphs();
            assert!(glyphs.iter().all(|glyph| glyph.key.glyph_id != 0));
            let actual: Vec<_> = glyphs
                .iter()
                .map(|glyph| f32::from(glyph.key.size_px_q4) / 16.0)
                .collect();
            let expected: Vec<_> = baseline.clone().map(|px| f32::from(px * scale)).collect();
            assert_eq!(actual, expected, "{palette} at root size {root_font_size}");
        }
    }
}

fn keycap_svg(svg: &'static str) -> Icon {
    let (header, paths) = svg.split_once('>').unwrap();
    let attribute = |source: &'static str, name| {
        source
            .split_once(&format!(" {name}=\""))
            .unwrap()
            .1
            .split_once('"')
            .unwrap()
            .0
    };
    let view_box: Vec<f32> = attribute(header, "viewBox")
        .split_ascii_whitespace()
        .map(|value| value.parse().unwrap())
        .collect();
    let [x, y, width, height] = view_box.try_into().unwrap();
    assert_eq!(attribute(header, "fill"), "none");
    assert_eq!(attribute(header, "stroke-linecap"), "round");
    assert_eq!(attribute(header, "stroke-linejoin"), "round");
    let stroke = attribute(header, "stroke-width").parse().unwrap();
    let (path, end) = paths.trim().split_once("/>").unwrap();
    assert!(path.starts_with("<path "));
    assert_eq!(end.trim(), "</svg>");
    Icon::new([IconPath::new(
        attribute(path, "d"),
        IconStyle::Stroke { width: stroke },
    )])
    .with_view_box(Rect::new(x, y, width, height))
}

#[test]
fn keycap_paths_fit_the_icon_viewbox_and_paint_at_16px() {
    let mut source = String::from(
        r#"@fret(1)

import { Icons } from "@fret_ui/icons"

export component Fixture() {
    row(bg: #000, gap: 4px, pad: 2px) {
"#,
    );
    for name in KEYCAPS {
        writeln!(
            source,
            "        icon &{name}($Icons.{name}, size: 16px, color: #fff)"
        )
        .unwrap();
    }
    source.push_str("    }\n}\n");

    let module = crate::package_fixtures::fixture(&source)
        .compile(fret_base::CONTROL_TAGS)
        .unwrap();
    let bundle =
        FretBundle::from_fretb(module.fretb_bytes().unwrap(), &Default::default()).unwrap();
    let textures = KEYCAPS.map(|name| {
        let suffix = format!("/icons/{name}.svg");
        let (id, asset) = (0..bundle.asset_count())
            .find_map(|id| {
                let asset = bundle.asset(id)?;
                bundle
                    .string(asset.path_id)?
                    .ends_with(&suffix)
                    .then_some((id, asset))
            })
            .unwrap_or_else(|| panic!("missing bundle asset for {name}"));
        (asset.digest, TextureId(id + 1))
    });
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mounted = bundle
        .mount(
            "Fixture",
            &mut tree,
            &mut store,
            BundleMountOptions {
                textures: &textures,
                ..Default::default()
            },
        )
        .unwrap();
    for (name, (_, texture)) in KEYCAPS.into_iter().zip(textures) {
        let node = mounted.named_node(name).unwrap();
        assert!(
            matches!(tree.kind(node), Some(NodeKind::Sprite { texture: actual, .. }) if *actual == texture),
            "{name}"
        );
        // Resolve the verified asset into a vector icon for CPU capture.
        let svg =
            crate::package_fixtures::source(&format!("@fret_ui/icons/assets/icons/{name}.svg"));
        tree.node_mut(node)
            .unwrap()
            .set_kind(NodeKind::Icon(keycap_svg(svg)))
            .unwrap();
    }

    let mut ui = FretTester::new(tree, store, mounted.root(), (200.0, 20.0));
    ui.set_screen_overlay(true);
    ui.pump(Duration::ZERO).unwrap();
    let icons = ui.draw_list().icons();
    assert_eq!(icons.len(), KEYCAPS.len());
    let capture = CpuGoldenRenderer::default().capture(&ui).unwrap();
    for (index, (name, icon)) in KEYCAPS.into_iter().zip(icons).enumerate() {
        assert_eq!(icon.view_box(), Icon::DEFAULT_VIEW_BOX, "{name}");
        let [path] = icon.paths() else {
            panic!("{name} must have one SVG path");
        };
        assert_eq!(path.style, IconStyle::Stroke { width: 2.25 }, "{name}");
        assert_eq!(path.line_cap, StrokeLineCap::Round, "{name}");
        assert_eq!(path.line_join, StrokeLineJoin::Round, "{name}");
        validate_svg(&path.data)
            .unwrap_or_else(|offset| panic!("{name} has invalid SVG at byte {offset}"));
        let geometry = bounds(path.data.as_ref(), Fill::NonZero, None);
        assert!(
            geometry.width() > 0.0 && geometry.height() > 0.0,
            "{name} has empty geometry"
        );
        for coordinate in [
            geometry.min.x,
            geometry.min.y,
            geometry.max.x,
            geometry.max.y,
        ] {
            assert!((0.0..=24.0).contains(&coordinate), "{name} at {coordinate}");
        }

        let cell = Rect::new(index as f32 * 20.0, 0.0, 20.0, 20.0);
        let icon_box = Rect::new(cell.x + 2.0, 2.0, 16.0, 16.0);
        let ink = capture
            .image
            .ink_bounds(cell, [0, 0, 0, 255], 0)
            .unwrap_or_else(|| panic!("{name} rasterized without ink"));
        assert_eq!(ink.intersection(icon_box), Some(ink), "{name} overflowed");
    }
}
