use std::{fs, io::BufReader, path::Path, process::Command};

use fret_data::{
    PathId,
    expr::{CompiledExpr, EvalScratch},
};
use fret_render::Color;
use serde_json::Value;

fn fret(dir: &Path, args: &[&str], success: bool) -> String {
    let output = Command::new(env!("CARGO_BIN_EXE_fret"))
        .current_dir(dir)
        .args(args)
        .output()
        .unwrap();
    assert_eq!(
        output.status.success(),
        success,
        "{args:?}\n{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr),
    );
    String::from_utf8(output.stdout).unwrap()
}

fn check(dir: &Path, path: &str, success: bool) -> Value {
    serde_json::from_str(&fret(dir, &["tokens", "check", path, "--json"], success)).unwrap()
}

fn color(source: &str) -> Color {
    CompiledExpr::compile_expr(source, |_| PathId::LOCALE_REV)
        .unwrap()
        .evaluate(&[], None, &mut EvalScratch::default(), None)
        .as_color()
        .unwrap()
}

#[test]
fn wcag_option_applies_to_text_in_every_theme() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let help = fret(dir, &["tokens", "check", "--help"], true);
    assert!(help.contains("--wcag <aa|aaa>"), "{help}");
    fs::write(
        dir.join("theme.fret"),
        r#"@fret(1)
@tokens {
    export surface.base: Color = #fff
    export text.primary: Color = #666
    export text.disabled: Color = #666
    export border.strong: Color = #666
}
theme high_contrast @theme(contrast: true) {
    @tokens { text.primary: #666 }
}
"#,
    )
    .unwrap();
    assert_eq!(check(dir, "theme.fret", false)["status"], "failed");
    for (level, minimum, success) in [("aa", 4.5, true), ("aaa", 7.0, false)] {
        let output = fret(
            dir,
            &["tokens", "check", "theme.fret", "--wcag", level, "--json"],
            success,
        );
        let report: Value = serde_json::from_str(&output).unwrap();
        let pairs = report["pairs"].as_array().unwrap();
        for (theme, disabled) in [("base", 3.0), ("high-contrast", 4.5)] {
            for (rule, expected) in [
                ("text", minimum),
                ("disabled-text", disabled),
                ("control-boundary", 3.0),
            ] {
                let pair = pairs
                    .iter()
                    .find(|pair| pair["theme"] == theme && pair["rule"] == rule)
                    .unwrap();
                assert_eq!(pair["min_cr"], expected, "{pair}");
            }
        }
    }
}

#[test]
fn failed_wcag_pairs_suggest_the_nearest_passing_lightness() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    fs::write(
        dir.join("low.fret"),
        include_str!("../fixtures/tokens/low.fret"),
    )
    .unwrap();
    let report = check(dir, "low.fret", false);
    let pairs = report["pairs"].as_array().unwrap();
    for minimum in [4.5, 7.0] {
        let pair = pairs
            .iter()
            .find(|pair| pair["foreground"] == "text.primary" && pair["min_cr"] == minimum)
            .unwrap();
        let suggestion = &pair["suggestion"];
        let lit = suggestion["replacement"].as_str().unwrap();
        let lightness = suggestion["lightness"].as_f64().unwrap();
        assert!(lightness < 0.7, "{suggestion}");
        let ratio = |ink: Color| {
            let luminance =
                0.2126 * f64::from(ink.r) + 0.7152 * f64::from(ink.g) + 0.0722 * f64::from(ink.b);
            1.05 / (luminance + 0.05)
        };
        assert!(
            ratio(Color::from_hex(lit).unwrap()) >= minimum,
            "{suggestion}"
        );
        assert!(ratio(color(&format!("oklch({}, 0.08, 245)", lightness + 0.003))) < minimum);
    }
    assert!(
        pairs
            .iter()
            .filter(|pair| pair["foreground"] == "text.muted")
            .all(|pair| pair.get("suggestion").is_none())
    );
}

#[test]
fn derives_distinct_semantic_states_that_pass_the_contrast_gate() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    for accent in ["oklch(0.69 0.26 340)", "#fff", "#000"] {
        fret(
            dir,
            &[
                "tokens",
                "derive",
                "--accent",
                accent,
                "--neutral",
                "#918999",
                "-o",
                "brand.fret",
            ],
            true,
        );
        let source = fs::read_to_string(dir.join("brand.fret")).unwrap();
        assert!(source.starts_with("@fret(1)\n"));
        let report = check(dir, "brand.fret", true);
        let pairs = report["pairs"].as_array().unwrap();
        for mode in ["light", "dark"] {
            for background in [
                "surface.base",
                "surface.raised",
                "surface.elevated",
                "surface.hover",
                "surface.pressed",
            ] {
                assert!(pairs.iter().any(|pair| pair["theme"] == mode
                    && pair["foreground"] == "text.primary"
                    && pair["background"] == background));
            }
            let accent = |background| {
                pairs
                    .iter()
                    .find(|pair| {
                        pair["theme"] == mode
                            && pair["foreground"] == "text.on-accent"
                            && pair["background"] == background
                    })
                    .unwrap()
            };
            let states = ["accent.primary", "accent.hover", "accent.active"]
                .map(|role| &accent(role)["background_color"]);
            assert!(
                states[0] != states[1] && states[1] != states[2] && states[0] != states[2],
                "{states:?}"
            );
            assert!(pairs.iter().any(|pair| pair["theme"] == mode
                && pair["foreground"] == "border.strong"
                && pair["min_cr"] == 3.0));
        }
    }
}

#[test]
fn imports_shadcn_cssvars_as_app_semantic_color_layers() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    fs::write(
        dir.join("shadcn.json"),
        include_str!("../fixtures/tokens/shadcn.json"),
    )
    .unwrap();
    fret(
        dir,
        &[
            "tokens",
            "import",
            "--from",
            "shadcn",
            "shadcn.json",
            "--output",
            "brand.fret",
        ],
        true,
    );
    let source = fs::read_to_string(dir.join("brand.fret")).unwrap();
    let blueprint = fret_data::parse_blueprint(&source).unwrap();
    blueprint.compile(&[]).unwrap();
    assert!(source.contains("surface.base: Color = #f6fbff"), "{source}");
    assert!(
        source.contains("text.on-accent: Color = #ffffff"),
        "{source}"
    );
    assert!(
        source.contains("border.focus: Color = #1670cabf"),
        "{source}"
    );
    assert!(
        source.contains("theme dark @theme(palette: \"dark\")"),
        "{source}"
    );
    assert!(source.contains("surface.base: #101828"), "{source}");
    assert!(!source.contains("chart-1"), "{source}");

    fs::write(
        dir.join("invalid.json"),
        r#"{"cssVars":{"dark":{"background":"var(--unknown)"}}}"#,
    )
    .unwrap();
    let output = Command::new(env!("CARGO_BIN_EXE_fret"))
        .current_dir(dir)
        .args(["tokens", "import", "--from", "shadcn", "invalid.json"])
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(String::from_utf8_lossy(&output.stderr).contains("cssVars.dark.background"));
}

#[test]
fn imported_and_derived_palettes_color_the_builtin_app_button() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    for (name, source) in [
        (
            "app-base.fret",
            include_str!("../fixtures/tokens/app-base.fret"),
        ),
        (
            "app-button.fret",
            include_str!("../fixtures/tokens/app-button.fret"),
        ),
        (
            "shadcn.json",
            include_str!("../fixtures/tokens/shadcn.json"),
        ),
    ] {
        fs::write(dir.join(name), source).unwrap();
    }

    fret(
        dir,
        &[
            "tokens",
            "import",
            "--from",
            "shadcn",
            "shadcn.json",
            "-o",
            "brand.fret",
        ],
        true,
    );
    assert_app_button_fills(
        dir,
        ["#0068a5", "#80c5ff"].map(|hex| Color::from_hex(hex).unwrap()),
    );

    fret(
        dir,
        &[
            "tokens",
            "derive",
            "--accent",
            "#254994",
            "--neutral",
            "#64748b",
            "-o",
            "brand.fret",
        ],
        true,
    );
    let report = check(dir, "brand.fret", true);
    let fills = ["light", "dark"].map(|mode| {
        let pair = report["pairs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|pair| {
                pair["theme"] == mode
                    && pair["foreground"] == "text.on-accent"
                    && pair["background"] == "accent.primary"
            })
            .unwrap();
        serde_json::from_value::<Color>(pair["background_color"].clone()).unwrap()
    });
    assert_ne!(fills[0], fills[1]);
    assert_app_button_fills(dir, fills);
}

fn assert_app_button_fills(dir: &Path, fills: [Color; 2]) {
    for (mode, fill) in ["light", "dark"].into_iter().zip(fills) {
        let image = format!("button-{mode}.png");
        let report = fret(
            dir,
            &[
                "preview",
                "app-button.fret",
                "--builtin",
                "--entry",
                "Main",
                "--theme",
                mode,
                "--backend",
                "cpu",
                "--size",
                "200x80",
                "--format",
                "json",
                "--out",
                &image,
            ],
            true,
        );
        let report: Value = serde_json::from_str(&report).unwrap();
        assert_eq!(report["phases"]["mount"], "passed", "{report}");
        assert!(
            report["semantics"]
                .as_object()
                .unwrap()
                .values()
                .any(|node| { node["role"] == "Button" && node["name"] == "Continue" }),
            "{report}"
        );
        let file = fs::File::open(dir.join(image)).unwrap();
        let mut reader = png::Decoder::new(BufReader::new(file)).read_info().unwrap();
        let mut pixels = vec![0; reader.output_buffer_size().unwrap()];
        let frame = reader.next_frame(&mut pixels).unwrap();
        assert_eq!(frame.color_type, png::ColorType::Rgba);
        let [red, green, blue, _] = fill.to_array();
        let expected = [red, green, blue].map(|channel| {
            let linear = channel.clamp(0.0, 1.0);
            let srgb = if linear <= 0.003_130_8 {
                12.92 * linear
            } else {
                1.055 * linear.powf(1.0 / 2.4) - 0.055
            };
            (srgb * 255.0).round() as u8
        });
        let count = pixels[..frame.buffer_size()]
            .as_chunks::<4>()
            .0
            .iter()
            .filter(|&&[r, g, b, a]| {
                a == 255
                    && [r, g, b]
                        .into_iter()
                        .zip(expected)
                        .all(|(actual, expected)| actual.abs_diff(expected) <= 1)
            })
            .count();
        assert!(
            count > 100,
            "{mode} Button fill {expected:?} covered {count} pixels"
        );
    }
}

#[test]
fn cli_round_trips_all_dtcg_modes_and_selects_one_by_name() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let help = fret(dir, &["tokens", "--help"], true);
    assert!(help.contains("[--theme <name> | --all-modes]"), "{help}");
    fs::write(
        dir.join("figma.json"),
        include_str!("../fixtures/tokens/figma.json"),
    )
    .unwrap();
    let source = fret(
        dir,
        &["tokens", "dtcg-to-fret", "figma.json", "-o", "mode.fret"],
        true,
    );
    assert!(source.is_empty());
    let source = fs::read_to_string(dir.join("mode.fret")).unwrap();
    fret_data::parse_blueprint(&source)
        .unwrap()
        .compile(&[])
        .unwrap();
    assert!(source.contains("palette.brand: #cc3300bf"), "{source}");
    assert!(source.contains("palette.brand-opacity: 0.875"), "{source}");
    let exported = fret(
        dir,
        &[
            "tokens",
            "fret-to-dtcg",
            "mode.fret",
            "--all-modes",
            "--out",
            "modes.json",
        ],
        true,
    );
    assert!(exported.is_empty());
    let output = fs::read_to_string(dir.join("modes.json")).unwrap();
    let value: Value = serde_json::from_str(&output).unwrap();
    let base = &value["palette"];
    let modes = &value["$extensions"]["fret"]["modes"];
    assert_eq!(base["brand"]["$value"]["colorSpace"], "display-p3");
    assert_eq!(
        base["brand"]["$extensions"]["com.figma"]["scopes"][0],
        "ALL_FILLS"
    );
    assert_eq!(modes["Light"]["palette"]["brand"], base["brand"]);
    let dark = &modes["Dark"]["palette"];
    assert_eq!(dark["brand"]["$value"]["colorSpace"], "oklch");
    assert_eq!(dark["interactive"]["$value"], "{palette.brand}");
    assert_eq!(
        dark["brand-opacity"]["$ref"],
        "#/palette/brand/$value/alpha"
    );
    assert_eq!(dark["surface"]["$value"]["colorSpace"], "srgb");
    assert_eq!(dark["surface"]["$value"]["hex"], "#141821");
    assert_eq!(dark["outline"], base["outline"]);
    let authored = fret(dir, &["tokens", "dtcg-to-fret", "modes.json"], true);
    assert!(
        authored.contains("@theme(palette: \"light\")"),
        "{authored}"
    );
    assert!(authored.contains("@theme(palette: \"dark\")"), "{authored}");
    let selected = fret(
        dir,
        &["tokens", "fret-to-dtcg", "mode.fret", "--theme", "Dark"],
        true,
    );
    assert!(selected.contains("0.734567890123456789"), "{selected}");
    assert!(selected.contains("\"colorSpace\": \"oklch\""), "{selected}");
    assert!(
        serde_json::from_str::<Value>(&selected)
            .unwrap()
            .get("$extensions")
            .is_none()
    );
    let single = fret(
        dir,
        &["tokens", "dtcg-to-fret", "figma.json", "--theme", "Dark"],
        true,
    );
    let selected = fret_data::parse_blueprint(&single).unwrap();
    assert_eq!(selected.declarations("theme").count(), 1);
    assert_eq!(selected.declarations("tokens").count(), 0);
    assert!(single.contains("palette.brand-opacity: 0.875"), "{single}");
    assert!(single.contains("0.734567890123456789"), "{single}");
    fret(
        dir,
        &[
            "tokens",
            "fret-to-dtcg",
            "mode.fret",
            "--all-modes",
            "--theme",
            "Dark",
        ],
        false,
    );
}

#[test]
fn tokens_studio_modes_use_selected_sets_and_precedence() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    fs::write(
        dir.join("studio.json"),
        include_str!("../fixtures/tokens/tokens-studio.json"),
    )
    .unwrap();
    fret(
        dir,
        &["tokens", "dtcg-to-fret", "studio.json", "-o", "studio.fret"],
        true,
    );
    let source = fs::read_to_string(dir.join("studio.fret")).unwrap();
    let blueprint = fret_data::parse_blueprint(&source).unwrap();
    assert_eq!(blueprint.declarations("theme").count(), 2);
    blueprint.compile(&[]).unwrap();

    let output = fret(
        dir,
        &[
            "tokens",
            "fret-to-dtcg",
            "studio.fret",
            "--all-modes",
            "-o",
            "modes.json",
        ],
        true,
    );
    assert!(output.is_empty());
    let output = fs::read_to_string(dir.join("modes.json")).unwrap();
    for component in ["0.921234567890123456789", "0.734567890123456789"] {
        assert!(output.contains(component), "{output}");
    }
    let value: Value = serde_json::from_str(&output).unwrap();
    let modes = &value["$extensions"]["fret"]["modes"];
    assert_eq!(
        modes["Day"]["accent"]["primary"]["$value"],
        "{swatches.brand}"
    );
    assert_eq!(
        modes["Day"]["accent"]["primary"]["$extensions"]["studio.tokens"]["originalType"],
        "color"
    );
    let night_accent = &modes["Night"]["accent"]["primary"]["$value"];
    assert_eq!(night_accent["colorSpace"], "srgb");
    assert_eq!(night_accent["hex"], "#334455");
    assert!(modes["Night"].get("day-only").is_none());
    fret(
        dir,
        &[
            "tokens",
            "dtcg-to-fret",
            "modes.json",
            "--theme",
            "Day",
            "-o",
            "day.fret",
        ],
        true,
    );
    let round_trip = fs::read_to_string(dir.join("day.fret")).unwrap();
    assert!(
        round_trip.contains("accent.primary: $(swatches.brand)"),
        "{round_trip}"
    );
    let selected = fret(
        dir,
        &["tokens", "fret-to-dtcg", "day.fret", "--theme", "Day"],
        true,
    );
    assert!(selected.contains("0.921234567890123456789"), "{selected}");
    let selected: Value = serde_json::from_str(&selected).unwrap();
    assert_eq!(selected, modes["Day"]);
}
