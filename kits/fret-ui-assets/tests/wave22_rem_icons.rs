use std::{fmt::Write, time::Duration};

use fret_core::layout::ViewportMetrics;
use fret_data::asset::{
    AssetBytes, AssetProvider, AssetUri, CompositeAssetProvider, LoadOutcome, MemoryAssetProvider,
    load_blueprint,
};
use fret_render::{Icon, IconStyle, Rect, StrokeLineCap, StrokeLineJoin};
use fret_test::{FretTester, golden::CpuGoldenRenderer};
use fret_ui_assets::BuiltinAssetProvider;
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
    "key-command",
    "key-option",
    "key-shift",
    "key-control",
    "key-enter",
    "key-backspace",
    "key-escape",
    "key-tab",
    "key-caps-lock",
    "key-space",
];

fn mount(source: String, size: [f32; 2]) -> FretTester {
    let builtin = BuiltinAssetProvider::new();
    let mut memory = MemoryAssetProvider::new(builtin.package_roots().clone());
    let uri = AssetUri::new("wave22.fret").unwrap();
    memory
        .insert(uri.as_str(), AssetBytes::Shared(source.into_bytes().into()))
        .unwrap();
    let mut assets = CompositeAssetProvider::new(memory, builtin).unwrap();
    let LoadOutcome::Ready(blueprint) = load_blueprint(&mut assets, &uri).unwrap() else {
        panic!("embedded registry fixture must load synchronously");
    };
    FretTester::mount(blueprint, "Fixture", size.into(), fret_base::CONTROL_TAGS).unwrap()
}

#[test]
fn official_font_tokens_scale_the_painted_component_text() {
    const VIEWPORT: [f32; 2] = [240.0, 768.0];

    for palette in ["light", "dark", "high-contrast"] {
        let mut source = format!(
            r#"@fret(1)
import "@fret-ui/app/components/button.fret" as app
import "@fret-ui/studio/components/inspector_section.fret"
import "@fret-ui/studio/components/status_bar.fret"
theme fixture {{
    import "@fret-ui/app/themes/{palette}.fret" as app
    import "@fret-ui/studio/themes/{palette}.fret"
}}
template Fixture {{
    col @theme(apply: "fixture") {{
        app::Button(label: "H")
        InspectorSection(label: "H", default_expanded: false)
"#
        );
        for (suffix, _) in APP_FONT_SIZES {
            writeln!(
                source,
                r#"        app::Button(label: "H") {{
            root {{ height: 54px; flex-shrink: 0 }}
            style (::part(caption)) {{ font-size: $(app::font.size-{suffix}) }}
        }}"#
            )
            .unwrap();
        }
        for (suffix, _) in STUDIO_FONT_SIZES {
            writeln!(
                source,
                r#"        StatusBar(label: "H") {{
            root {{ height: 40px }}
            style (::part(label)) {{ font-size: $(font.size-{suffix}) }}
        }}"#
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

#[test]
fn keycap_paths_fit_the_icon_viewbox_and_paint_at_16px() {
    let mut source = String::from(
        r#"@fret(1)
import "@fret-ui/icons/index.fret" as icons
template Fixture {
    row {
        bg: #000
        gap: 4px
        padding: 2px
"#,
    );
    for name in KEYCAPS {
        writeln!(
            source,
            "        icons::Icon(path: $(icons::icon.{name}), color: #fff)"
        )
        .unwrap();
    }
    source.push_str("    }\n}\n");

    let mut ui = mount(source, [200.0, 20.0]);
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
