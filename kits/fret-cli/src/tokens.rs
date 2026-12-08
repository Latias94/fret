mod color;
mod contrast;
mod palette;

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    fs,
    path::PathBuf,
};

use fret_core::UiTree;
use fret_data::{
    BlueprintEntry, BlueprintNode, DataStore, PropExpr, SourceSpan, UiBlueprint, UiValue,
    asset::{LoadOutcome, load_blueprint},
    expr::CompiledExpr,
};
use fret_render::Color;
use fret_tooling::{ByteSpan, Diagnostic, Severity, standard_tags};
use serde::Serialize;

use crate::{CliResult, check, files::Sources, next, set_once, source_option, utf8, write_output};

const CHECK_USAGE: &str = "Usage: fret tokens check <entry.fret> [--wcag <aa|aaa>] [--apca] \
[--apca-threshold <Lc>] [--json] [--root <dir>] [--package @org/pkg=<dir>]... [--builtin]";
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
            Some("--root" | "--package" | "--builtin") => {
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
    let (files, entry) = sources.resolve(&entry.ok_or(CHECK_USAGE)?)?;
    let uri = files.project_uri(&entry)?;
    let mut provider = files.into_provider()?;
    let mut report = Report {
        uri: uri.as_str(),
        status: "failed",
        apca: apca.then_some("0.0.98G-4g"),
        pairs: Vec::new(),
        diagnostics: Vec::new(),
    };
    let tags = standard_tags();
    match load_blueprint(&mut *provider, &uri) {
        Ok(LoadOutcome::Ready(blueprint)) => match blueprint.clone().compile(&tags) {
            Ok(_) => inspect(&mut report, &blueprint, options),
            Err(error) => {
                report.diagnostics = fret_tooling::check_error(&error, uri.as_str(), &tags)
            }
        },
        Ok(LoadOutcome::Pending { uris, .. }) => {
            report.diagnostics.extend(
                uris.iter()
                    .map(|uri| Diagnostic::unresolved(uri.as_str(), "waiting for token source")),
            );
        }
        Err(error) => report.diagnostics = check::load_diagnostics(&error, &uri, &tags),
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
struct Report<'a> {
    uri: &'a str,
    status: &'static str,
    apca: Option<&'static str>,
    pairs: Vec<Pair>,
    diagnostics: Vec<Diagnostic>,
}

impl Report<'_> {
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

impl Site {
    fn new(blueprint: &UiBlueprint, span: SourceSpan) -> Self {
        let mut site = Self {
            uri: "<source>".into(),
            span: span.into(),
            line: 1,
            column: 1,
        };
        if let Some(source) = blueprint.source_snapshot(span.file_id) {
            if let Some(uri) = source.uri() {
                site.uri = uri.to_string();
            }
            let start = span.start.min(source.bytes().len());
            let offsets = source.line_offsets();
            site.line = offsets.partition_point(|&offset| offset <= start);
            let prefix = &source.bytes()[offsets[site.line - 1]..start];
            site.column = String::from_utf8_lossy(prefix).chars().count() + 1;
        }
        site
    }

    fn error(self, message: String) -> Diagnostic {
        let mut diagnostic = Diagnostic::unresolved(&self.uri, message);
        diagnostic.code = "E_TOKENS";
        diagnostic.span = self.span;
        diagnostic.line = self.line;
        diagnostic.column = self.column;
        diagnostic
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

type Definitions<'a> = BTreeMap<String, &'a BlueprintNode>;

fn token_blocks<'a>(blueprint: &UiBlueprint, nodes: &'a [BlueprintNode]) -> Definitions<'a> {
    nodes
        .iter()
        .filter(|node| node.tag == "tokens")
        .flat_map(|block| &block.children)
        .map(|token| {
            (
                blueprint
                    .canonical_token(token.span.file_id, &token.tag)
                    .into_owned(),
                token,
            )
        })
        .collect()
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

fn inspect(report: &mut Report<'_>, blueprint: &UiBlueprint, options: ContrastOptions) {
    let base = token_blocks(blueprint, &blueprint.declarations);
    let mut light = base.clone();
    let mut dark = base.clone();
    let mut contrast = Definitions::new();
    let mut has_palette = false;
    let mut has_dark = false;
    let mut named_layers = Vec::new();
    for theme in blueprint.declarations("theme") {
        let name = theme
            .arg(0)
            .and_then(BlueprintEntry::as_str)
            .unwrap_or_default();
        let palette = theme.prop("color-scheme").and_then(BlueprintEntry::as_str);
        let layer = token_blocks(blueprint, &theme.children);
        if theme
            .prop("high-contrast")
            .is_some_and(|entry| entry.value == PropExpr::Literal(UiValue::Bool(true)))
            || matches!(name, "high_contrast" | "high-contrast") && palette.is_none()
        {
            contrast.extend(layer);
        } else {
            match palette.unwrap_or(name) {
                "light" => {
                    has_palette = true;
                    light.extend(layer);
                }
                "dark" => {
                    has_palette = true;
                    has_dark = true;
                    dark.extend(layer);
                }
                _ if !layer.is_empty() => named_layers.push((
                    blueprint
                        .canonical_name(theme.span.file_id, name)
                        .into_owned(),
                    layer,
                )),
                _ => {}
            }
        }
    }

    if !light.is_empty() {
        inspect_layer(
            report,
            blueprint,
            if has_palette { "light" } else { "base" },
            &light,
            false,
            options,
        );
    }
    if has_dark && !dark.is_empty() {
        inspect_layer(report, blueprint, "dark", &dark, false, options);
    }
    if !contrast.is_empty() {
        let mut high = if has_dark { dark } else { light.clone() };
        high.extend(contrast.clone());
        inspect_layer(report, blueprint, "high-contrast", &high, true, options);
        if has_dark && !light.is_empty() {
            light.extend(contrast);
            if light != high {
                inspect_layer(
                    report,
                    blueprint,
                    "high-contrast-light",
                    &light,
                    true,
                    options,
                );
            }
        }
    }
    for (name, layer) in named_layers {
        let mut definitions = base.clone();
        definitions.extend(layer);
        inspect_layer(report, blueprint, &name, &definitions, false, options);
    }
    if report.pairs.is_empty() && report.diagnostics.is_empty() {
        report.diagnostics.push(Diagnostic::unresolved(
            report.uri,
            "no supported semantic color pairs",
        ));
    }
}

fn inspect_layer(
    report: &mut Report<'_>,
    blueprint: &UiBlueprint,
    theme: &str,
    definitions: &Definitions<'_>,
    high_contrast: bool,
    options: ContrastOptions,
) {
    let colors = resolve(blueprint, theme, definitions, &mut report.diagnostics);
    let scopes: BTreeSet<_> = definitions
        .keys()
        .map(|key| key.rsplit_once("::").map_or("$", |(scope, _)| scope))
        .collect();
    let first = report.pairs.len();
    for scope in scopes {
        let key = |name: &str| {
            if scope == "$" {
                format!("${name}")
            } else {
                format!("{scope}::{name}")
            }
        };
        let mut measure = |rule: Rule, fg: &str, bg: &str| {
            let (foreground, background) = (key(fg), key(bg));
            let (Some(fg), Some(bg)) = (definitions.get(&foreground), definitions.get(&background))
            else {
                return;
            };
            let (Some(fg), Some(bg)) = (fg.arg(0), bg.arg(0)) else {
                return;
            };
            let foreground_color = colors.get(&foreground).copied();
            let background_color = colors.get(&background).copied();
            let min_cr = rule.ratio(high_contrast, options.wcag);
            let min_lc = options
                .apca
                .map(|threshold| if rule == Rule::Text { threshold } else { 30.0 });
            let opaque_surface = colors
                .get(&key("surface.base"))
                .copied()
                .filter(|color| color.a == 1.0);
            let metrics = foreground_color.zip(background_color).and_then(|(fg, bg)| {
                contrast::measure(fg, bg, opaque_surface, options.apca.is_some())
            });
            let (cr, lc, message) = match metrics {
                Some((cr, lc)) => (Some(cr), lc, None),
                None if foreground_color.is_none() || background_color.is_none() => (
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
            let suggestion = foreground_color.zip(background_color).and_then(|(fg, bg)| {
                cr.filter(|cr| *cr < min_cr)?;
                contrast::suggest(fg, bg, opaque_surface, min_cr, min_lc)
            });
            report.pairs.push(Pair {
                theme: theme.into(),
                rule: rule.name(),
                status: if passed { "passed" } else { "failed" },
                foreground: foreground[1..].into(),
                background: background[1..].into(),
                foreground_source: Site::new(blueprint, fg.span),
                background_source: Site::new(blueprint, bg.span),
                foreground_color,
                background_color,
                cr,
                min_cr,
                lc,
                min_lc,
                message,
                suggestion,
            });
        };
        for surface in SURFACES {
            for foreground in ["text.primary", "text.secondary", "text.muted"] {
                measure(Rule::Text, foreground, surface);
            }
            measure(Rule::Disabled, "text.disabled", surface);
            measure(Rule::Boundary, "border.focus", surface);
            measure(Rule::Boundary, "focus.ring", surface);
            measure(Rule::Boundary, "border.strong", surface);
            measure(Rule::Boundary, "border.control", surface);
            if !definitions.contains_key(&key("border.strong"))
                && !definitions.contains_key(&key("border.control"))
            {
                measure(Rule::Boundary, "border.default", surface);
            }
        }
        measure(
            Rule::Text,
            "text.placeholder",
            if definitions.contains_key(&key("surface.input")) {
                "surface.input"
            } else {
                "surface.base"
            },
        );
        measure(Rule::Text, "accent.text", "surface.base");
        for accent in ["accent.primary", "accent.hover", "accent.active"] {
            measure(Rule::Text, "text.on-accent", accent);
        }
    }
    if report.pairs.len() == first {
        report.diagnostics.push(Diagnostic::unresolved(
            report.uri,
            format!("{theme}: no supported semantic color pairs"),
        ));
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

fn resolve(
    blueprint: &UiBlueprint,
    theme: &str,
    definitions: &Definitions<'_>,
    diagnostics: &mut Vec<Diagnostic>,
) -> BTreeMap<String, Color> {
    let mut store = DataStore::new();
    let paths: BTreeMap<_, _> = definitions
        .keys()
        .map(|name| (name.as_str(), store.path(name)))
        .collect();
    let mut plan = Vec::new();
    for (name, token) in definitions {
        let Some(entry) = token.arg(0) else {
            continue;
        };
        let site = Site::new(blueprint, entry.span);
        let target = |path: &str| {
            let canonical = blueprint.canonical_token(entry.span.file_id, path);
            paths
                .get(canonical.as_ref())
                .or_else(|| paths.get(path))
                .copied()
        };
        let expression = match &entry.value {
            PropExpr::Literal(value) => {
                let _ = store.set(paths[name.as_str()], value.clone());
                continue;
            }
            PropExpr::Token(path) => target(path)
                .map(CompiledExpr::Direct)
                .ok_or_else(|| format!("unknown token `{path}`")),
            PropExpr::Expression(source) => {
                let mut missing = None;
                let result = CompiledExpr::compile_expr(source, |path| {
                    target(path).unwrap_or_else(|| {
                        missing.get_or_insert_with(|| {
                            format!("unknown token or non-token read `{path}`")
                        });
                        fret_data::PathId::LOCALE_REV
                    })
                });
                match missing {
                    Some(message) => Err(message),
                    None => result.map_err(|error| error.message.to_string()),
                }
            }
            _ => Err("expected a literal or token expression".into()),
        };
        match expression {
            Ok(expression) => plan.push((paths[name.as_str()], Some(expression))),
            Err(message) => {
                diagnostics.push(site.error(format!("{theme}: {}: {message}", &name[1..])))
            }
        }
    }
    if let Err(error) = store.replace_computed(plan) {
        if let Some((name, token)) = definitions.first_key_value() {
            diagnostics.push(Site::new(blueprint, token.span).error(format!(
                "{theme}: cannot resolve token graph (starting at {}): {error}",
                &name[1..]
            )));
        }
        return BTreeMap::new();
    }
    store.flush(&mut UiTree::new());
    paths
        .into_iter()
        .filter_map(|(name, id)| {
            let color = store.get(id).and_then(UiValue::as_color);
            let node = definitions[name];
            if color.is_none()
                && node.prop("@type").and_then(BlueprintEntry::as_str) == Some("Color")
            {
                let site = Site::new(blueprint, node.arg(0).map_or(node.span, |entry| entry.span));
                diagnostics.push(site.error(format!(
                    "{theme}: {} did not resolve to a Color",
                    &name[1..]
                )));
            }
            color.map(|color| (name.to_owned(), color))
        })
        .collect()
}
