use std::{fs, io::BufReader, path::Path, process::Command};

use fret_data::runtime::FretBundle;
use fret_render::{Color, oklab_to_linear_srgb};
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

#[test]
fn package_facades_check_the_base_and_named_themes_and_report_missing_exports() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::create_dir_all(root.join("palette/src")).unwrap();
    fs::write(root.join("palette/fret.toml"), "[package]\nname = '@vendor/palette'\nversion = '1.0.0'\nrole = 'library'\n[exports]\n'.' = 'src/theme.fret'\n'./colors' = 'src/theme.fret'\n").unwrap();
    fs::write(
        root.join("palette/src/theme.fret"),
        r#"@fret(1)
export tokens Palette {
    surface { base: Color = #ffffff }
    text { primary: Color = #eeeeee }
}
export theme light for Palette {
    text { primary = #111111 }
}
"#,
    )
    .unwrap();
    let inspect = |uri| {
        serde_json::from_str::<Value>(&fret(
            root,
            &[
                "tokens",
                "check",
                uri,
                "--package",
                "@vendor/palette=palette",
                "--json",
            ],
            false,
        ))
        .unwrap()
    };
    for uri in ["@vendor/palette", "@vendor/palette/colors"] {
        let report = inspect(uri);
        let pairs = report["pairs"].as_array().unwrap();
        for (theme, status) in [("base", "failed"), ("light", "passed")] {
            assert!(
                pairs.iter().any(|pair| pair["theme"] == theme
                    && pair["status"] == status
                    && pair["foreground_source"]["uri"] == "@vendor/palette/src/theme.fret"),
                "{report}"
            );
        }
    }
    let report = inspect("@vendor/palette/missing");
    assert_eq!(report["status"], "failed");
    assert!(
        report["diagnostics"]
            .to_string()
            .contains("missing from [exports]"),
        "{report}"
    );
}

#[test]
fn wcag_option_applies_to_text_in_every_theme() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    let help = fret(dir, &["tokens", "check", "--help"], true);
    assert!(help.contains("--wcag <aa|aaa>"), "{help}");
    fs::create_dir(dir.join("src")).unwrap();
    fs::write(
        dir.join("fret.toml"),
        "[package]\nname = 'contrast'\nversion = '0.1.0'\nrole = 'app'\nentry = 'src/theme.fret'\n",
    )
    .unwrap();
    fs::write(
        dir.join("src/theme.fret"),
        r#"@fret(1)

export tokens Palette {
    surface { base: Color = #fff }
    text {
        primary: Color = #666
        disabled: Color = $Palette.text.primary
    }
    border { strong: Color = #666 }
}
export theme light for Palette {}
export theme high_contrast for Palette extends light {
    text { primary = #666 }
}
"#,
    )
    .unwrap();
    assert_eq!(check(dir, "src/theme.fret", false)["status"], "failed");
    for (level, minimum, success) in [("aa", 4.5, true), ("aaa", 7.0, false)] {
        let output = fret(
            dir,
            &[
                "tokens",
                "check",
                "src/theme.fret",
                "--wcag",
                level,
                "--json",
            ],
            success,
        );
        let report: Value = serde_json::from_str(&output).unwrap();
        let pairs = report["pairs"].as_array().unwrap();
        for (theme, disabled) in [("light", 3.0), ("high-contrast", 4.5)] {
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
    let report: Value = serde_json::from_str(&fret(
        dir,
        &[
            "tokens",
            "check",
            "src/theme.fret",
            "--wcag",
            "aa",
            "--apca-threshold",
            "100",
            "--json",
        ],
        false,
    ))
    .unwrap();
    let pair = report["pairs"]
        .as_array()
        .unwrap()
        .iter()
        .find(|pair| pair["theme"] == "light" && pair["rule"] == "text")
        .unwrap();
    assert_eq!(pair["status"], "failed", "{pair}");
    assert_eq!(pair["min_lc"], 100.0, "{pair}");
    assert!(pair["cr"].as_f64().unwrap() >= 4.5, "{pair}");
    assert!(pair["lc"].as_f64().unwrap().abs() < 100.0, "{pair}");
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
        let hue = 245_f64.to_radians();
        let [r, g, b] =
            oklab_to_linear_srgb([lightness + 0.003, 0.08 * hue.cos(), 0.08 * hue.sin()]);
        assert!(ratio(Color::from_linear(r as f32, g as f32, b as f32, 1.0)) < minimum);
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
        for mode in ["app_palette_light", "app_palette_dark"] {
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
                            && pair["foreground"] == "text.on_accent"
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
    FretBundle::compile_single_module(&source).unwrap();
    assert!(source.contains("export tokens AppPalette"), "{source}");
    assert!(source.contains("base: Color = #f6fbff"), "{source}");
    assert!(source.contains("on_accent: Color = #ffffff"), "{source}");
    assert!(source.contains("focus: Color = #1670cabf"), "{source}");
    assert!(
        source.contains("theme app_palette_dark for AppPalette"),
        "{source}"
    );
    assert!(source.contains("base = #101828"), "{source}");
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
    let project = dir.join("preview");
    fs::create_dir_all(project.join("src")).unwrap();
    fs::write(
        project.join("fret.toml"),
        "[package]\nname = 'brand_preview'\nversion = '0.1.0'\nrole = 'app'\nentry = 'src/app-button.fret'\n\n[dependencies]\n\"@fret_ui/app\" = '1.0.0'\n",
    )
    .unwrap();
    for (name, source) in [
        (
            "src/app-base.fret",
            include_str!("../fixtures/tokens/app-base.fret"),
        ),
        (
            "src/app-button.fret",
            include_str!("../fixtures/tokens/app-button.fret"),
        ),
        (
            "shadcn.json",
            include_str!("../fixtures/tokens/shadcn.json"),
        ),
    ] {
        if name.ends_with(".fret") {
            fs::write(project.join(name), source).unwrap();
        } else {
            fs::write(dir.join(name), source).unwrap();
        }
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
            "preview/src/brand.fret",
        ],
        true,
    );
    assert_app_button_fills(
        &project,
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
    let fills = ["app_palette_light", "app_palette_dark"].map(|mode| {
        let pair = report["pairs"]
            .as_array()
            .unwrap()
            .iter()
            .find(|pair| {
                pair["theme"] == mode
                    && pair["foreground"] == "text.on_accent"
                    && pair["background"] == "accent.primary"
            })
            .unwrap();
        serde_json::from_value::<Color>(pair["background_color"].clone()).unwrap()
    });
    assert_ne!(fills[0], fills[1]);
    fs::copy(dir.join("brand.fret"), project.join("src/brand.fret")).unwrap();
    assert_app_button_fills(&project, fills);
}

fn assert_app_button_fills(dir: &Path, fills: [Color; 2]) {
    for ((mode, entry), fill) in [("light", "LightButton"), ("dark", "DarkButton")]
        .into_iter()
        .zip(fills)
    {
        let image = format!("button-{mode}.png");
        let report = fret(
            dir,
            &[
                "preview",
                "src/app-button.fret",
                "--builtin",
                "--entry",
                entry,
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
fn all_modes_uses_entry_bindings_and_preserves_dp_and_module_local_colors() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    fs::write(
        root.join("palette.fret"),
        r#"@fret(1)
const base_color: Color = #112233
const mode_color: Color = #445566
export tokens Palette {
    ink: Color = base_color
    gap: Length = 12dp
}
export theme shown for Palette { ink = mode_color }
theme hidden for Palette { ink = #8899aa }
"#,
    )
    .unwrap();
    fs::write(
        root.join("entry.fret"),
        r#"@fret(1)
import { Palette, shown } from "./palette.fret"
const base_color: Color = #ffffff
const mode_color: Color = #ffffff
"#,
    )
    .unwrap();
    let report = fret(
        root,
        &[
            "tokens",
            "fret-to-dtcg",
            "entry.fret",
            "--all-modes",
            "--out",
            "modes.json",
        ],
        true,
    );
    assert!(report.is_empty());
    let document: Value =
        serde_json::from_slice(&fs::read(root.join("modes.json")).unwrap()).unwrap();
    let modes = document["$extensions"]["fret"]["modes"]
        .as_object()
        .unwrap();
    assert_eq!(modes.len(), 1, "{modes:?}");
    let base = document
        .as_object()
        .unwrap()
        .iter()
        .filter(|(key, _)| *key != "$extensions")
        .map(|(_, value)| value.to_string())
        .collect::<String>();
    assert!(base.contains("#112233"), "{document}");
    assert!(
        modes
            .values()
            .next()
            .unwrap()
            .to_string()
            .contains("#445566"),
        "{modes:?}"
    );
    let restored = fret(root, &["tokens", "dtcg-to-fret", "modes.json"], true);
    assert!(restored.contains("12dp"), "{restored}");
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
    FretBundle::compile_single_module(&source).unwrap();
    assert!(source.contains("brand: Color = #cc3300bf"), "{source}");
    assert!(source.contains("\"brand-opacity\" = 0.875"), "{source}");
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
        authored.contains("theme dtcg_theme_4c69676874 for DtcgTokens"),
        "{authored}"
    );
    assert!(
        authored.contains("theme dtcg_theme_4461726b for DtcgTokens"),
        "{authored}"
    );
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
    FretBundle::compile_single_module(&single).unwrap();
    assert_eq!(single.matches("export theme ").count(), 1);
    assert_eq!(single.matches("export tokens ").count(), 1);
    assert!(
        single.contains("\"brand-opacity\": Number = 0.875"),
        "{single}"
    );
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
    assert_eq!(source.matches("export theme ").count(), 2);
    FretBundle::compile_single_module(&source).unwrap();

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
        round_trip.contains("primary: Color = $DtcgMode") && round_trip.contains(".swatches.brand"),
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
