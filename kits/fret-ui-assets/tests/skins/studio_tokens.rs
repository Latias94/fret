use std::{fmt::Write, time::Duration};

use fret_core::layout::{Length, ViewportMetrics};
use fret_render::{Color, linear_srgb_to_oklab, oklab_to_linear_srgb};
use fret_test::{Finder, FretTester};

use super::common::unique;

const PALETTES: [&str; 4] = ["dark", "slate_dark", "light", "high_contrast"];
const SURFACES: [&str; 10] = [
    "viewport", "track", "frame", "input", "panel", "section", "control", "hover", "pressed",
    "overlay",
];
const FONT_SIZES: [(&str, f32); 4] = [("2xs", 0.6875), ("sm", 0.6875), ("md", 0.75), ("lg", 1.0)];
const DENSITIES: [&str; 5] = ["row", "input", "section", "chrome", "status"];
const AXES: [&str; 4] = ["x", "y", "z", "w"];
const STATUSES: [&str; 4] = ["danger", "warning", "success", "info"];
const KEYFRAMES: [&str; 4] = ["none", "keyed", "animated", "driven"];
const BORDERS: [&str; 7] = [
    "hairline",
    "subtle",
    "separator",
    "default",
    "control",
    "strong",
    "focus",
];
const SURFACE_COLORS: [[&str; 10]; 4] = [
    [
        "#111111", "#141414", "#1B1B1B", "#171717", "#212121", "#272727", "#2E2E2E", "#383838",
        "#292929", "#303030",
    ],
    [
        "#111112", "#141416", "#1B1B1E", "#171719", "#212125", "#27272B", "#2E2E33", "#38383D",
        "#29292E", "#303035",
    ],
    [
        "#D4D4D8", "#E4E4E8", "#DFDFE3", "#FFFFFF", "#ECECEF", "#F4F4F6", "#FFFFFF", "#E2E2E7",
        "#D5D5DC", "#FBFBFD",
    ],
    [
        "#000000", "#08080A", "#050506", "#0A0A0D", "#111114", "#18181D", "#1F1F26", "#2A2A34",
        "#14141A", "#141418",
    ],
];

fn palette_export(file: &str) -> &str {
    match file {
        "dark" => "studio_dark",
        "light" => "studio_light",
        "high_contrast" => "studio_high_contrast",
        _ => file,
    }
}

fn mount_palette(file: &str, density_theme: Option<&str>) -> FretTester {
    let theme = palette_export(file);
    let layers = density_theme.map_or_else(
        || theme.to_owned(),
        |density| format!("[{theme}, {density}]"),
    );
    let mut source = format!(
        r#"@fret(1)

import {{ StudioTokens }} from "@fret_ui/studio/themes/dark.fret"
import {{ {theme} }} from "@fret_ui/studio/themes/{file}.fret"
import {{ StudioDensityTokens, touch }} from "@fret_ui/studio/themes/density.fret"

export component Fixture() {{
    col(w: 100%) @theme(apply: {layers}) {{
"#
    );
    let colors = SURFACES
        .into_iter()
        .chain(["base", "raised", "elevated"])
        .map(|name| format!("surface.{name}"))
        .chain(BORDERS.map(|name| format!("border.{name}")))
        .chain(KEYFRAMES.map(|name| format!("keyframe.{name}")))
        .chain(
            AXES.into_iter()
                .flat_map(|axis| [format!("axis.{axis}.base"), format!("axis.{axis}.ink")]),
        )
        .chain(
            STATUSES
                .into_iter()
                .flat_map(|name| [format!("status.{name}"), format!("status.{name}_tint")]),
        )
        .chain(
            [
                "text.primary",
                "text.secondary",
                "text.muted",
                "text.disabled",
                "text.on_accent",
                "rim.highlight",
                "signal.hdr.accent",
                "signal.hdr.warning",
                "signal.hdr.clip",
                "accent.primary",
                "accent.text",
                "accent.subtle",
                "accent.hover",
                "accent.active",
            ]
            .map(str::to_owned),
        );
    for name in colors {
        writeln!(
            source,
            r#"        frame(key: "{name}", w: 1px, h: 1px, bg: $StudioTokens.{name})"#
        )
        .unwrap();
    }
    for (name, _) in FONT_SIZES {
        writeln!(
            source,
            r#"        text("H", key: "size_{name}", font_size: $StudioTokens.font.size_{name})"#
        )
        .unwrap();
    }
    for name in ["sans", "ui", "mono"] {
        writeln!(
            source,
            r#"        text("H", key: "{name}", font_family: $StudioTokens.font.{name})"#
        )
        .unwrap();
    }
    for name in DENSITIES {
        writeln!(
            source,
            r#"        frame(key: "{name}", w: 1px, h: $StudioDensityTokens.density.{name})"#
        )
        .unwrap();
    }
    source.push_str("    }\n}\n");
    mount(source, (160.0, 480.0))
}

fn mount(source: String, size: (f32, f32)) -> FretTester {
    let blueprint = crate::package_fixtures::fixture(&source);
    FretTester::mount(blueprint, "Fixture", size, fret_base::CONTROL_TAGS).unwrap()
}

#[test]
fn studio_component_text_scales_from_the_new_rem_baseline() {
    for file in PALETTES {
        let theme = palette_export(file);
        let mut ui = mount(
            format!(
                r#"@fret(1)

import {{ {theme} }} from "@fret_ui/studio/themes/{file}.fret"

import {{ StatusBar }} from "@fret_ui/studio/components/status_bar.fret"

export component Fixture() {{
    frame(w: 100%) @theme(apply: {theme}) {{
        StatusBar(label: "H", w: 160px, h: 40px)
    }}
}}
"#
            ),
            (160.0, 40.0),
        );
        for (root_font_size, expected) in [(16.0, 11.0), (32.0, 22.0)] {
            ui.set_viewport(ViewportMetrics {
                root_font_size,
                ..ViewportMetrics::new([160.0, 40.0])
            });
            ui.pump(Duration::ZERO).unwrap();
            let [glyph] = ui.draw_list().glyphs() else {
                panic!("expected one status-label glyph in {theme}");
            };
            assert_ne!(glyph.key.glyph_id, 0);
            assert_eq!(f32::from(glyph.key.size_px_q4) / 16.0, expected, "{theme}");
        }
    }
}

fn paint(ui: &FretTester, name: &str) -> Color {
    ui.tree
        .style(unique(ui, Finder::Key(name)))
        .unwrap()
        .background
}

fn font(ui: &FretTester, name: &str) -> fret_core::text::TextStyle {
    ui.tree
        .text_style(unique(ui, Finder::Key(name)))
        .unwrap()
        .clone()
}

fn density(ui: &FretTester, name: &str) -> f32 {
    ui.tree
        .bounds(unique(ui, Finder::Key(name)))
        .unwrap()
        .height
}

fn luminance(color: Color) -> f32 {
    0.2126 * color.r + 0.7152 * color.g + 0.0722 * color.b
}

fn contrast(ink: Color, ground: Color) -> f32 {
    assert_eq!([ink.a, ground.a], [1.0, 1.0]);
    let (ink, ground) = (luminance(ink), luminance(ground));
    (ink.max(ground) + 0.05) / (ink.min(ground) + 0.05)
}

fn oklab(color: Color) -> [f64; 3] {
    linear_srgb_to_oklab([color.r, color.g, color.b].map(f64::from))
}

fn mix(start: Color, end: Color, amount: f64) -> Color {
    let [l, a, b] = oklab(start);
    let [end_l, end_a, end_b] = oklab(end);
    let [r, g, b] = oklab_to_linear_srgb([
        l + (end_l - l) * amount,
        a + (end_a - a) * amount,
        b + (end_b - b) * amount,
    ])
    .map(|channel| channel as f32);
    Color::from_linear(r, g, b, 1.0)
}

#[test]
fn studio_palette_keeps_the_calibrated_surfaces_typography_and_density() {
    for (theme, surfaces) in PALETTES.into_iter().zip(SURFACE_COLORS) {
        let mut ui = mount_palette(theme, None);
        ui.pump_until_settled().unwrap();
        let paint = |name: &str| paint(&ui, name);
        for (surface, hex) in SURFACES.into_iter().zip(surfaces) {
            let color = paint(&format!("surface.{surface}"));
            assert_eq!(color, Color::from_hex(hex).unwrap(), "{theme}/{surface}");
            if theme == "dark" {
                let [_, a, b] = oklab(color);
                assert!(
                    a.hypot(b) <= 0.0005,
                    "Studio Neutral Dark surface.{surface} must be strictly achromatic (C=0), got {}",
                    a.hypot(b)
                );
            } else if theme == "slate_dark" {
                let [_, a, b] = oklab(color);
                let ceiling = if surface == "hover" { 0.011 } else { 0.010 };
                assert!(a.hypot(b) <= ceiling, "{theme}/{surface}");
            }
        }
        if matches!(theme, "dark" | "slate_dark") {
            let ramp = [
                "viewport", "track", "input", "frame", "panel", "section", "pressed", "control",
                "overlay", "hover",
            ];
            for pair in ramp.windows(2) {
                let lo = luminance(paint(&format!("surface.{}", pair[0])));
                let hi = luminance(paint(&format!("surface.{}", pair[1])));
                assert!(
                    lo < hi,
                    "{theme}: expected surface.{} ({lo:.5}) < surface.{} ({hi:.5})",
                    pair[0],
                    pair[1]
                );
            }
        }
        for (alias, role) in [
            ("base", "frame"),
            ("raised", "panel"),
            ("elevated", "section"),
        ] {
            assert_eq!(
                paint(&format!("surface.{alias}")),
                paint(&format!("surface.{role}"))
            );
        }
        assert!(
            luminance(paint("surface.pressed")) < luminance(paint("surface.hover")),
            "{theme}"
        );
        for (name, value) in FONT_SIZES {
            assert_eq!(
                ui.tree
                    .effective_font_size(unique(&ui, Finder::Key(&format!("size_{name}")))),
                Some(Length::Rem(value)),
                "{theme}"
            );
        }
        let sans = font(&ui, "sans").font_family;
        assert_eq!(
            sans.as_str(),
            "Inter Variable, Inter, Noto Sans, system-ui, sans-serif"
        );
        assert_eq!(font(&ui, "ui").font_family, sans);
        assert_eq!(
            font(&ui, "mono").font_family.as_str(),
            "JetBrains Mono, ui-monospace, monospace"
        );
        for (name, size) in DENSITIES.into_iter().zip([24.0, 22.0, 26.0, 28.0, 22.0]) {
            assert_eq!(density(&ui, name), size, "{theme}/density.{name}");
        }
    }
}

#[test]
fn studio_ink_and_affordances_keep_contrast_on_their_workbench_surfaces() {
    let mut axis_identity = None;
    for theme in PALETTES {
        let mut ui = mount_palette(theme, None);
        ui.pump_until_settled().unwrap();
        let paint = |name: &str| paint(&ui, name);
        let high_contrast = theme == "high_contrast";
        let check = |ink: &str, ground: &str, floor| {
            let ratio = contrast(paint(ink), paint(ground));
            assert!(
                ratio >= floor,
                "{theme}: {ink} on {ground} is {ratio:.2}:1, expected {floor}:1"
            );
        };
        for surface in ["surface.panel", "surface.input"] {
            let ground = paint(surface);
            let [primary, secondary, muted, disabled] = [
                "text.primary",
                "text.secondary",
                "text.muted",
                "text.disabled",
            ]
            .map(|ink| contrast(paint(ink), ground));
            assert!(primary > secondary && secondary > muted && muted > disabled);
            check("text.muted", surface, 4.5);
            if high_contrast {
                assert!(disabled >= 5.0, "{theme}/{surface}: {disabled:.2}:1");
            } else {
                assert!(
                    (2.3..=3.2).contains(&disabled),
                    "{theme}/{surface}: {disabled:.2}:1"
                );
            }
            check("border.control", surface, 3.0);
        }
        for surface in SURFACES {
            check("text.secondary", &format!("surface.{surface}"), 4.5);
        }
        for border in BORDERS {
            assert_eq!(
                paint(&format!("border.{border}")).a,
                1.0,
                "{theme}/{border}"
            );
        }
        let (separator, rim) = match theme {
            "dark" => ("#393939", "#FFFFFF0F"),
            "slate_dark" => ("#393940", "#FFFFFF0F"),
            "light" => ("#CDCDD6", "#FFFFFFCC"),
            _ => ("#767686", "#FFFFFF29"),
        };
        assert_eq!(
            paint("border.separator"),
            Color::from_hex(separator).unwrap()
        );
        assert_eq!(paint("rim.highlight"), Color::from_hex(rim).unwrap());
        if theme == "dark" {
            let ratio = contrast(paint("border.separator"), paint("surface.panel"));
            assert!((1.38..=1.41).contains(&ratio), "got {ratio:.3}");
        }
        for signal in ["accent", "warning", "clip"] {
            let color = paint(&format!("signal.hdr.{signal}"));
            assert_eq!(color.a, 1.0, "{theme}/signal.hdr.{signal}");
        }
        for surface in [
            "surface.input",
            "surface.panel",
            "surface.overlay",
            "surface.control",
            "surface.hover",
        ] {
            check("border.focus", surface, 3.0);
        }

        assert_ne!(paint("accent.primary"), paint("accent.text"));
        check("accent.primary", "surface.panel", 3.0);
        check(
            "accent.text",
            "accent.subtle",
            if matches!(theme, "dark" | "slate_dark") {
                7.0
            } else {
                4.5
            },
        );
        let on_accent = paint("text.on_accent");
        let accent = paint("accent.primary");
        for fill in [
            accent,
            mix(accent, paint("accent.hover"), 0.25),
            paint("accent.active"),
        ] {
            // On checked and mixed boxes the glyph and inset focus stroke share this ink.
            let ratio = contrast(on_accent, fill);
            assert!(
                ratio >= 4.5,
                "{theme}: checked checkbox contrast {ratio:.2}:1"
            );
        }

        let bases = AXES.map(|axis| paint(&format!("axis.{axis}.base")));
        assert_eq!(bases, *axis_identity.get_or_insert(bases));
        for axis in AXES {
            let ink = format!("axis.{axis}.ink");
            for role in [format!("axis.{axis}.base"), ink.clone()] {
                let [_, a, b] = oklab(paint(&role));
                let range = if theme == "high_contrast" && role == ink {
                    0.10..=0.17
                } else {
                    0.14..=0.17
                };
                assert!(range.contains(&a.hypot(b)), "{theme}/{role}");
            }
            for surface in ["surface.control", "surface.hover", "surface.section"] {
                check(&ink, surface, 4.5);
            }
        }
        for role in STATUSES {
            let ink = format!("status.{role}");
            check(&ink, "surface.overlay", 4.5);
            check(&ink, &format!("status.{role}_tint"), 4.5);
        }
        let danger = paint("status.danger");
        let destructive_press = mix(paint("status.danger_tint"), danger, 0.08);
        assert!(
            contrast(danger, destructive_press) >= 4.5,
            "{theme}: destructive press"
        );
        for role in KEYFRAMES {
            for surface in ["surface.panel", "surface.hover", "surface.pressed"] {
                check(&format!("keyframe.{role}"), surface, 4.5);
            }
        }
    }
}

#[test]
fn studio_touch_density_layer_scales_all_workbench_rows_to_touch_targets() {
    let mut ui = mount_palette("dark", Some("touch"));
    ui.pump_until_settled().unwrap();
    for (name, size) in DENSITIES.into_iter().zip([32.0, 30.0, 34.0, 36.0, 28.0]) {
        assert_eq!(density(&ui, name), size, "touch/density.{name}");
    }
}
