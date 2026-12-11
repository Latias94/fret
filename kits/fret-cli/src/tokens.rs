mod color;
mod contrast;
mod palette;

use std::{ffi::OsString, fs, path::PathBuf};

use fret_cli::dtcg::{self, ColorLayer, ColorSlot, source::load_entry};
use fret_render::Color;
use fret_tooling::{ByteSpan, Diagnostic, Severity};
use serde::Serialize;

use crate::{CliResult, check, files::Sources, next, set_once, source_option, utf8, write_output};

const CHECK_USAGE: &str = "Usage: fret tokens check <entry.fret> [--wcag <aa|aaa>] [--apca] \
    [--apca-threshold <Lc>] [--json] [--root <dir>] [--package @org/pkg=<dir>]... [--builtin] [--catalog <path>]";
pub(super) const IMPORT_USAGE: &str =
    "Usage: fret tokens import --from shadcn <theme.json> [-o|--output|--out <theme.fret>]";
pub(super) const DERIVE_USAGE: &str =
    "Usage: fret tokens derive --accent <color> --neutral <color> [-o|--output|--out <theme.fret>]";

pub(super) fn import_run(mut args: impl Iterator<Item = OsString>) -> CliResult<bool> {
    let mut from = None;
    let mut input = None;
    let mut output = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-h" | "--help") => {
                println!("{IMPORT_USAGE}");
                return Ok(true);
            }
            Some("--from") => set_once(&mut from, utf8(next(&mut args, &arg)?)?, "--from")?,
            Some("-o" | "--output" | "--out") => set_once(
                &mut output,
                PathBuf::from(next(&mut args, &arg)?),
                "--output",
            )?,
            Some(flag) if flag.starts_with('-') => {
                return Err(format!("unknown option {arg:?}").into());
            }
            _ => set_once(&mut input, PathBuf::from(arg), "input")?,
        }
    }
    if from.as_deref() != Some("shadcn") {
        return Err(IMPORT_USAGE.into());
    }
    let input = input.ok_or(IMPORT_USAGE)?;
    let source = palette::import_shadcn(&fs::read_to_string(&input)?)
        .map_err(|error| format!("{}: {error}", input.display()))?;
    write_output(output.as_deref(), &source)?;
    Ok(true)
}

pub(super) fn derive_run(mut args: impl Iterator<Item = OsString>) -> CliResult<bool> {
    let mut accent = None;
    let mut neutral = None;
    let mut output = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-h" | "--help") => {
                println!(
                    "{DERIVE_USAGE}\nColors accept CSS OKLCH, HSL or hex. Generates light and dark palettes as sRGB hex tokens."
                );
                return Ok(true);
            }
            Some("--accent") => set_once(&mut accent, utf8(next(&mut args, &arg)?)?, "--accent")?,
            Some("--neutral") => {
                set_once(&mut neutral, utf8(next(&mut args, &arg)?)?, "--neutral")?
            }
            Some("-o" | "--output" | "--out") => set_once(
                &mut output,
                PathBuf::from(next(&mut args, &arg)?),
                "--output",
            )?,
            _ => return Err(format!("unknown argument {arg:?}\n{DERIVE_USAGE}").into()),
        }
    }
    let source = palette::derive(&accent.ok_or(DERIVE_USAGE)?, &neutral.ok_or(DERIVE_USAGE)?)?;
    write_output(output.as_deref(), &source)?;
    Ok(true)
}

pub(super) fn run(mut args: impl Iterator<Item = OsString>) -> CliResult<bool> {
    let mut sources = Sources::default();
    let mut entry = None;
    let mut threshold: Option<f64> = None;
    let mut apca = false;
    let mut wcag = None;
    let mut json = false;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-h" | "--help") => {
                println!(
                    "{CHECK_USAGE}\n--wcag aa requires 4.5:1 for text in every layer. --wcag aaa requires 7:1.\nWithout --wcag, text uses AA in ordinary layers and AAA in high-contrast layers.\nNon-text cues require 3:1. Disabled text requires 3:1 (4.5:1 in high contrast).\nWCAG failures suggest the nearest passing OKLCH lightness when one exists.\nAPCA defaults to |Lc| ≥ 60 for active text and 30 for disabled text and non-text cues."
                );
                return Ok(true);
            }
            Some("--root" | "--package" | "--builtin" | "--catalog") => {
                source_option(&mut sources, &arg, &mut args)?
            }
            Some("--wcag") => {
                let value = utf8(next(&mut args, &arg)?)?;
                let level = match value.to_ascii_lowercase().as_str() {
                    "aa" => Wcag::Aa,
                    "aaa" => Wcag::Aaa,
                    _ => return Err("expected --wcag aa or --wcag aaa".into()),
                };
                set_once(&mut wcag, level, "--wcag")?;
            }
            Some("--apca") => apca = true,
            Some("--apca-threshold") => {
                let value = utf8(next(&mut args, &arg)?)?.parse()?;
                set_once(&mut threshold, value, "--apca-threshold")?;
                apca = true;
            }
            Some("--json") => json = true,
            Some(flag) if flag.starts_with('-') => {
                return Err(format!("unknown option {arg:?}").into());
            }
            _ => set_once(&mut entry, PathBuf::from(arg), "entry")?,
        }
    }
    let threshold = threshold.unwrap_or(60.0);
    if !(0.0 < threshold && threshold <= 108.0) {
        return Err("expected a finite --apca-threshold in (0, 108]".into());
    }

    let options = ContrastOptions {
        wcag,
        apca: apca.then_some(threshold),
    };
    let entry = entry.ok_or(CHECK_USAGE)?;
    let mut report = Report {
        uri: entry.display().to_string(),
        status: "failed",
        apca: apca.then_some("0.0.98G-4g"),
        pairs: Vec::new(),
        diagnostics: Vec::new(),
    };
    let inspected = (|| -> CliResult<()> {
        let (files, path) = sources.resolve(&entry)?;
        let uri = files.project_uri(&path)?;
        report.uri = uri.to_string();
        let mut provider = files.provider()?;
        report.diagnostics = check::inspect(
            &files,
            &mut *provider,
            std::slice::from_ref(&uri),
            false,
            None,
            false,
            None,
        )?
        .diagnostics;
        if report
            .diagnostics
            .iter()
            .any(|item| item.severity == Severity::Error)
        {
            return Ok(());
        }
        let (entry, modules) = load_entry(&mut *provider, &uri)?;
        for layer in dtcg::color_layers(&entry, &modules)? {
            inspect_layer(&mut report, &layer, options);
        }
        if report.pairs.is_empty() {
            return Err("no supported semantic color pairs".into());
        }
        Ok(())
    })();
    if let Err(error) = inspected {
        let diagnostic = if let Some(catalog) =
            error.downcast_ref::<fret_tooling::catalog::ProjectCatalogError>()
        {
            catalog.diagnostic(&catalog.path.to_string_lossy())
        } else {
            Diagnostic::unresolved(&report.uri, error.to_string())
        };
        report.diagnostics.push(diagnostic);
    }
    let success = !report.pairs.is_empty()
        && report.pairs.iter().all(|pair| pair.status == "passed")
        && !report
            .diagnostics
            .iter()
            .any(|item| item.severity == Severity::Error);
    if success {
        report.status = "passed";
    }
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        report.write_text();
    }
    Ok(success)
}

#[derive(Serialize)]
struct Report {
    uri: String,
    status: &'static str,
    apca: Option<&'static str>,
    pairs: Vec<Pair>,
    diagnostics: Vec<Diagnostic>,
}

impl Report {
    fn write_text(&self) {
        for diagnostic in &self.diagnostics {
            eprintln!("{diagnostic}");
        }
        for pair in self.pairs.iter().filter(|pair| pair.status == "failed") {
            eprintln!(
                "{}:{}:{} [{} / {}] {} on {} (background {}:{}:{}) — {}",
                pair.foreground_source.uri,
                pair.foreground_source.line,
                pair.foreground_source.column,
                pair.theme,
                pair.rule,
                pair.foreground,
                pair.background,
                pair.background_source.uri,
                pair.background_source.line,
                pair.background_source.column,
                pair.message
                    .as_deref()
                    .unwrap_or("contrast below threshold"),
            );
            if let Some(cr) = pair.cr {
                eprintln!("  CR {cr:.6}:1 (minimum {}:1)", pair.min_cr);
            }
            if let (Some(lc), Some(min)) = (pair.lc, pair.min_lc) {
                eprintln!("  Lc {lc:+.6} (minimum |Lc| {min})");
            }
            if let Some(suggestion) = &pair.suggestion {
                eprintln!(
                    "  help: try {} for {} (OKLCH L {:.6}, CR {:.6}:1)",
                    suggestion.replacement, pair.foreground, suggestion.lightness, suggestion.cr
                );
            }
        }
        println!("tokens check {} ({} pairs)", self.status, self.pairs.len());
    }
}

#[derive(Serialize)]
struct Site {
    uri: String,
    span: ByteSpan,
    line: usize,
    column: usize,
}

impl From<&ColorSlot> for Site {
    fn from(slot: &ColorSlot) -> Self {
        Self {
            uri: slot.uri.to_string(),
            span: ByteSpan {
                start: slot.start as usize,
                end: slot.end as usize,
            },
            line: slot.line,
            column: slot.column,
        }
    }
}

#[derive(Serialize)]
struct Pair {
    theme: String,
    rule: &'static str,
    status: &'static str,
    foreground: String,
    background: String,
    foreground_source: Site,
    background_source: Site,
    foreground_color: Option<Color>,
    background_color: Option<Color>,
    cr: Option<f64>,
    min_cr: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    lc: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    min_lc: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    message: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    suggestion: Option<contrast::Suggestion>,
}

#[derive(Clone, Copy)]
enum Wcag {
    Aa,
    Aaa,
}

#[derive(Clone, Copy)]
struct ContrastOptions {
    wcag: Option<Wcag>,
    apca: Option<f64>,
}

fn inspect_layer(report: &mut Report, layer: &ColorLayer, options: ContrastOptions) {
    let ColorLayer {
        theme,
        high_contrast,
        namespace,
        slots,
    } = layer;
    let mut measure = |rule: Rule, foreground: &str, background: &str| {
        let (Some(fg), Some(bg)) = (slots.get(foreground), slots.get(background)) else {
            return;
        };
        let qualified = |slot: &str| {
            if namespace.is_empty() {
                slot.to_owned()
            } else {
                format!("{namespace}::{slot}")
            }
        };
        let min_cr = rule.ratio(*high_contrast, options.wcag);
        let min_lc = options
            .apca
            .map(|threshold| if rule == Rule::Text { threshold } else { 30.0 });
        let opaque_surface = slots
            .get("surface.base")
            .and_then(|slot| slot.color)
            .filter(|color| color.a == 1.0);
        let metrics = fg
            .color
            .zip(bg.color)
            .and_then(|(fg, bg)| contrast::measure(fg, bg, opaque_surface, options.apca.is_some()));
        let (cr, lc, message) = match metrics {
            Some((cr, lc)) => (Some(cr), lc, None),
            None if fg.color.is_none() || bg.color.is_none() => (
                None,
                None,
                Some("expected two resolved Color tokens".into()),
            ),
            None => (
                None,
                None,
                Some("translucent background needs an opaque surface.base token".into()),
            ),
        };
        let passed = cr.is_some_and(|cr| cr >= min_cr)
            && min_lc.is_none_or(|min| lc.is_some_and(|lc| lc.abs() >= min));
        let suggestion = fg.color.zip(bg.color).and_then(|(fg, bg)| {
            cr.filter(|cr| *cr < min_cr)?;
            contrast::suggest(fg, bg, opaque_surface, min_cr, min_lc)
        });
        report.pairs.push(Pair {
            theme: theme.to_owned(),
            rule: rule.name(),
            status: if passed { "passed" } else { "failed" },
            foreground: qualified(foreground),
            background: qualified(background),
            foreground_source: fg.into(),
            background_source: bg.into(),
            foreground_color: fg.color,
            background_color: bg.color,
            cr,
            min_cr,
            lc,
            min_lc,
            message,
            suggestion,
        });
    };
    for &surface in SURFACES {
        for foreground in ["text.primary", "text.secondary", "text.muted"] {
            measure(Rule::Text, foreground, surface);
        }
        measure(Rule::Disabled, "text.disabled", surface);
        for boundary in [
            "border.focus",
            "focus.ring",
            "border.strong",
            "border.control",
        ] {
            measure(Rule::Boundary, boundary, surface);
        }
        if !slots.contains_key("border.strong") && !slots.contains_key("border.control") {
            measure(Rule::Boundary, "border.default", surface);
        }
    }
    let input = if slots.contains_key("surface.input") {
        "surface.input"
    } else {
        "surface.base"
    };
    measure(Rule::Text, "text.placeholder", input);
    measure(Rule::Text, "accent.text", "surface.base");
    for accent in ["accent.primary", "accent.hover", "accent.active"] {
        measure(Rule::Text, "text.on_accent", accent);
    }
}

const SURFACES: &[&str] = &[
    "surface.base",
    "surface.raised",
    "surface.elevated",
    "surface.overlay",
    "surface.input",
    "surface.control",
    "surface.hover",
    "surface.pressed",
];

#[derive(PartialEq, Eq, Clone, Copy)]
enum Rule {
    Text,
    Disabled,
    Boundary,
}

impl Rule {
    fn name(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::Disabled => "disabled-text",
            Self::Boundary => "control-boundary",
        }
    }

    fn ratio(self, high: bool, wcag: Option<Wcag>) -> f64 {
        match (self, high, wcag) {
            (Self::Text, _, Some(Wcag::Aaa)) | (Self::Text, true, None) => 7.0,
            (Self::Text, _, _) | (Self::Disabled, true, _) => 4.5,
            _ => 3.0,
        }
    }
}
