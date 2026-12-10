use std::{collections::BTreeMap, fmt::Write};

use fret_data::runtime::FretBundle;
use serde_json::Value;

use super::{
    Rule,
    color::{CssColor, Oklch},
    contrast,
};
use crate::{CliResult, color::hex};

type Palette = BTreeMap<&'static str, String>;

pub(super) fn derive(accent: &str, neutral: &str) -> CliResult<String> {
    let seed = |text, flag| {
        let color = CssColor::parse(text)
            .ok_or_else(|| format!("{flag}: expected an OKLCH, HSL or hex color"))?
            .oklch();
        if color.alpha != 1.0 {
            return Err(format!("{flag}: expected an opaque seed color"));
        }
        Ok(color)
    };
    let accent = seed(accent, "--accent")?;
    let neutral = seed(neutral, "--neutral")?;
    write(
        &derived(accent, neutral, false)?,
        &derived(accent, neutral, true)?,
    )
}

fn derived(accent: Oklch, neutral: Oklch, dark: bool) -> CliResult<Palette> {
    let neutral = Oklch {
        chroma: neutral.chroma.min(0.035),
        ..neutral
    };
    let base = if dark {
        0.13 + 0.11 * neutral.lightness
    } else {
        0.94 + 0.04 * neutral.lightness
    };
    let surfaces = [
        ("surface.base", 0.0, 0.0),
        ("surface.raised", 0.012, 0.032),
        ("surface.elevated", -0.022, 0.060),
        ("surface.overlay", 0.020, 0.082),
        ("surface.input", 0.008, 0.015),
        ("surface.hover", -0.046, 0.095),
        ("surface.pressed", -0.080, 0.125),
    ]
    .map(|(role, light_offset, dark_offset)| {
        (
            role,
            neutral.tone((base + if dark { dark_offset } else { light_offset }).min(1.0)),
        )
    });
    let mut palette = Palette::new();
    palette.extend(
        surfaces
            .iter()
            .map(|(role, tone)| (*role, hex(tone.srgb()))),
    );
    let end = if dark { 1.0 } else { 0.0 };
    let passes = |ink, background, rule: Rule| {
        contrast::measure(ink, background, None, false)
            .is_some_and(|(cr, _)| cr >= rule.ratio(false, None))
    };
    let on_surfaces = |ink, rule| {
        surfaces
            .iter()
            .all(|(_, tone)| passes(ink, tone.projected(), rule))
    };
    for (role, light, dark_lightness, rule) in [
        ("text.primary", 0.22, 0.96, Rule::Text),
        ("text.secondary", 0.34, 0.86, Rule::Text),
        ("text.muted", 0.47, 0.74, Rule::Text),
        ("text.disabled", 0.54, 0.64, Rule::Disabled),
        ("border.default", 0.60, 0.60, Rule::Boundary),
        ("border.strong", 0.54, 0.66, Rule::Boundary),
    ] {
        let lightness = if dark { dark_lightness } else { light };
        let tone = contrast::toward(
            Oklch {
                lightness,
                ..neutral
            },
            end,
            |ink| on_surfaces(ink, rule),
        )
        .ok_or_else(|| format!("cannot derive a contrasting {role}"))?;
        palette.insert(role, hex(tone.srgb()));
    }
    let on_accent = Oklch {
        lightness: 1.0 - end,
        chroma: 0.0,
        hue: 0.0,
        alpha: 1.0,
    };
    let accent = Oklch {
        lightness: accent.lightness.clamp(0.14, 0.86),
        ..accent
    };
    let solid = contrast::toward(accent, end, |fill| {
        on_surfaces(fill, Rule::Boundary) && passes(on_accent.projected(), fill, Rule::Text)
    })
    .ok_or("cannot derive a contrasting accent.primary")?;
    let direction = if dark { 1.0 } else { -1.0 };
    for (role, offset) in [
        ("accent.primary", 0.0),
        ("accent.hover", 0.055),
        ("accent.active", 0.11),
    ] {
        let lightness = (solid.lightness + direction * offset).clamp(0.0, 1.0);
        let state = contrast::toward(
            Oklch {
                lightness,
                ..accent
            },
            end,
            |fill| {
                on_surfaces(fill, Rule::Boundary) && passes(on_accent.projected(), fill, Rule::Text)
            },
        )
        .ok_or_else(|| format!("cannot derive a contrasting {role}"))?;
        palette.insert(role, hex(state.srgb()));
    }
    let focus = contrast::toward(solid, end, |ink| on_surfaces(ink, Rule::Boundary))
        .ok_or("cannot derive a contrasting border.focus")?;
    palette.insert("border.focus", hex(focus.srgb()));
    palette.insert("text.on_accent", hex(on_accent.srgb()));
    for (role, target) in [
        ("text.placeholder", "text.muted"),
        ("text.caret", "text.primary"),
        ("accent.brand", "accent.primary"),
    ] {
        palette.insert(role, format!("$AppPalette.{target}"));
    }
    Ok(palette)
}

const SHADCN_ROLES: &[(&str, &[&str])] = &[
    ("background", &["surface.base", "surface.input"]),
    ("foreground", &["text.primary", "text.caret"]),
    ("card", &["surface.raised"]),
    ("popover", &["surface.overlay"]),
    ("secondary", &["surface.elevated"]),
    ("secondary-foreground", &["text.secondary"]),
    ("muted", &["surface.pressed"]),
    ("muted-foreground", &["text.muted", "text.placeholder"]),
    ("primary", &["accent.primary", "accent.brand"]),
    ("primary-foreground", &["text.on_accent"]),
    ("accent", &["accent.subtle", "surface.hover"]),
    ("border", &["border.default"]),
    ("input", &["border.strong"]),
    ("ring", &["border.focus"]),
    (
        "destructive",
        &["status.danger", "status.danger_ink", "status.danger_solid"],
    ),
    ("destructive-foreground", &["status.danger_on_solid"]),
];

pub(super) fn import_shadcn(source: &str) -> CliResult<String> {
    let data: Value = serde_json::from_str(source)?;
    let modes = data
        .get("cssVars")
        .and_then(Value::as_object)
        .ok_or("expected a cssVars object")?;
    let palette = |mode| -> CliResult<Palette> {
        let Some(vars) = modes.get(mode) else {
            return Ok(Palette::new());
        };
        let vars = vars
            .as_object()
            .ok_or_else(|| format!("expected a cssVars.{mode} object"))?;
        let mut palette = Palette::new();
        for &(var, roles) in SHADCN_ROLES {
            if let Some(value) = vars.get(var).or_else(|| vars.get(&format!("--{var}"))) {
                let color = value
                    .as_str()
                    .and_then(CssColor::parse)
                    .ok_or_else(|| {
                        format!("cssVars.{mode}.{var}: expected an OKLCH, HSL or hex color")
                    })?
                    .source();
                palette.extend(roles.iter().map(|&role| (role, color.clone())));
            }
        }
        Ok(palette)
    };
    let (mut light, dark) = (palette("light")?, palette("dark")?);
    if light.is_empty() && dark.is_empty() {
        return Err("no supported app color roles in cssVars.light or cssVars.dark".into());
    }
    for (role, color) in &dark {
        light.entry(role).or_insert_with(|| color.clone());
    }
    write(&light, &dark)
}

fn write(light: &Palette, dark: &Palette) -> CliResult<String> {
    let mut output = String::from("@fret(1)\n\nexport tokens AppPalette {\n");
    write_fields(&mut output, light, ": Color")?;
    output.push_str("}\n\nexport theme app_palette_light for AppPalette {}\n");
    if !dark.is_empty() {
        output.push_str("\nexport theme app_palette_dark for AppPalette {\n");
        write_fields(&mut output, dark, "")?;
        output.push_str("}\n");
    }
    FretBundle::compile_single_module(&output)?;
    Ok(output)
}

fn write_fields(output: &mut String, palette: &Palette, annotation: &str) -> std::fmt::Result {
    let mut current = "";
    for (role, value) in palette {
        let (group, field) = role.split_once('.').expect("a grouped palette role");
        if current != group {
            if !current.is_empty() {
                output.push_str("    }\n");
            }
            writeln!(output, "    {group} {{")?;
            current = group;
        }
        writeln!(output, "        {field}{annotation} = {value}")?;
    }
    if !current.is_empty() {
        output.push_str("    }\n");
    }
    Ok(())
}
