use std::{collections::BTreeSet, fmt, sync::Arc};

use fret_data::{
    BlueprintError, SourceSpan, UiBlueprint,
    asset::{AssetProvider, AssetStatus},
    parse_blueprint,
    patch::{CompiledModule, CustomTagSpec},
    schema::{BUILTIN_TAGS, GENERAL_PROPS, PropType, property_kind},
};
use serde::{Deserialize, Serialize};

use crate::{ByteSpan, EditError, Source, TextEdit, format::tokens, sha256};

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warning,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Diagnostic {
    pub severity: Severity,
    pub code: &'static str,
    pub uri: String,
    pub version: Option<String>,
    pub span: ByteSpan,
    pub message: String,
    pub fix: Option<String>,
    pub edits: Vec<TextEdit>,
    #[serde(skip)]
    pub line: usize,
    #[serde(skip)]
    pub column: usize,
    #[serde(skip)]
    snippet: Option<String>,
}

impl Diagnostic {
    /// One line with one-based Unicode scalar coordinates. Control characters are removed.
    pub fn compact(&self) -> String {
        let one_line = |value: &str| {
            value
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
                .replace(char::is_control, "")
        };
        let code = self.code;
        let message = one_line(&self.message);
        let fix = self
            .fix
            .as_deref()
            .map_or_else(String::new, |fix| format!(" | fix: {}", one_line(fix)));
        let uri = self.uri.replace(char::is_control, "");
        format!(
            "{uri}:{}:{} [{code}] {message}{fix}",
            self.line, self.column
        )
    }

    pub fn render_json(diagnostics: &[Self]) -> serde_json::Result<String> {
        serde_json::to_string_pretty(diagnostics)
    }

    pub fn unresolved(uri: &str, message: impl Into<String>) -> Self {
        Self::new(
            uri,
            None,
            ByteSpan::default(),
            message.into(),
            Severity::Error,
        )
    }

    fn new(
        uri: &str,
        version: Option<String>,
        span: ByteSpan,
        message: String,
        severity: Severity,
    ) -> Self {
        Self {
            severity,
            code: "E000_COMPILER",
            uri: uri.into(),
            version,
            span,
            message,
            fix: None,
            edits: Vec::new(),
            line: 1,
            column: 1,
            snippet: None,
        }
    }

    pub(crate) fn warning(
        blueprint: &UiBlueprint,
        span: SourceSpan,
        uri: &str,
        code: &'static str,
        message: String,
        fix: String,
    ) -> Self {
        let snapshot = blueprint.source_snapshot(span.file_id);
        let source = snapshot.map(|source| source.bytes());
        let uri = snapshot
            .and_then(|source| source.uri())
            .map_or(uri, |uri| uri.as_str());
        let mut result = Self::new(
            uri,
            source.map(sha256),
            span.into(),
            message,
            Severity::Warning,
        );
        result.code = code;
        result.fix = Some(fix);
        if let Some(snapshot) = snapshot {
            let start = result.span.start.min(snapshot.bytes().len());
            let offsets = snapshot.line_offsets();
            result.line = offsets.partition_point(|&offset| offset <= start);
            let prefix = &snapshot.bytes()[offsets[result.line - 1]..start];
            result.column = String::from_utf8_lossy(prefix).chars().count() + 1;
        }
        result
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        let severity = match self.severity {
            Severity::Error => "error",
            Severity::Warning => "warning",
        };
        write!(output, "{severity}: {}", self.compact())?;
        if let Some(snippet) = &self.snippet {
            let column = self.column.min(snippet.chars().count() + 1);
            write!(output, "\n{snippet}\n{:>column$}", '^')?;
        }
        Ok(())
    }
}

/// Adapts parser, loader, and compiler diagnostics to one public wire format.
pub fn check_error(error: &BlueprintError, uri: &str, tags: &[CustomTagSpec]) -> Vec<Diagnostic> {
    adapt(error, uri, tags, Severity::Error)
}

fn adapt(
    error: &BlueprintError,
    uri: &str,
    tags: &[CustomTagSpec],
    severity: Severity,
) -> Vec<Diagnostic> {
    if error.diagnostics.is_empty() {
        let mut result = Diagnostic::new(
            uri,
            None,
            error.span.into(),
            error.message.clone(),
            severity,
        );
        classify(&mut result, "", None, tags);
        return vec![result];
    }
    error
        .diagnostics
        .iter()
        .map(|diagnostic| {
            let source = diagnostic.source().bytes();
            let mut result = Diagnostic::new(
                diagnostic.uri.as_deref().unwrap_or(uri),
                Some(sha256(source)),
                diagnostic.span.into(),
                diagnostic.message.clone(),
                severity,
            );
            result.line = diagnostic.line;
            result.column = diagnostic.column;
            result.snippet = Some(diagnostic.snippet.to_string());
            let text = std::str::from_utf8(source).ok();
            let subject = text
                .and_then(|text| text.get(result.span.start..result.span.end))
                .unwrap_or_default();
            classify(&mut result, subject, diagnostic.suggestion.as_deref(), tags);
            result
        })
        .collect()
}

fn classify(
    result: &mut Diagnostic,
    subject: &str,
    suggested: Option<&str>,
    tags: &[CustomTagSpec],
) {
    let message = result.message.clone();
    let mut names = message.split('`').skip(1).step_by(2);
    let first = names.next().unwrap_or_default();
    let second = names.next().unwrap_or_default();
    if result.severity == Severity::Warning {
        result.code = "W001_ANALYSIS";
    } else if message.contains("reserved keyword") && matches!(subject, "true" | "false" | "null") {
        mechanical(
            result,
            "E001_KDL_BARE_BOOL",
            0,
            subject.len(),
            format!("#{subject}"),
        );
    } else if message == "unknown KDL keyword" && hex_color(subject) {
        mechanical(
            result,
            "E002_KDL_HEX_COLOR",
            0,
            subject.len(),
            format!("\"{subject}\""),
        );
    } else if let Some(number) = subject
        .strip_suffix("px")
        .filter(|number| number.parse::<f64>().is_ok())
    {
        result.code = "E003_KDL_UNIT";
        result.fix = Some(format!("use `{number}` or `\"{subject}\"`"));
    } else if message.starts_with("invalid style selector") && disallowed_selector(first) {
        result.code = "E031_DISALLOWED_CSS_COMBINATOR";
        result.fix = Some("for O(1) styling, pass a value with `provide`/`consume`, project `:checked` or `data-*` on the styled node, or target a semantic `::part(name)` from the control's `ControlSpec`. Use an authored node for `::before` or `::after`".into());
    } else if message.starts_with("unknown property")
        || message.starts_with("unknown style property")
        || message.starts_with('`') && message.contains("` was removed.")
    {
        result.code = "E021_UNKNOWN_PROP";
        let first = first.trim_end_matches(':');
        result.fix = match first {
            "pointer-events" => {
                Some("use `pointer-filter` (for example `pointer-filter=ignore-tree`)".into())
            }
            "overflow" if subject.contains("hidden") || message.contains("style") => {
                Some("use `clip-children #true` in styles or `clip-children=#true` inline".into())
            }
            "overflow" | "overflow-x" | "overflow-y" => {
                Some("use `clip-children #true` or a `scroll_view` with `scroll-axis`".into())
            }
            _ => suggested
                .or_else(|| nearest(first, property_names(tags, second), 3))
                .map(did_you_mean),
        };
    } else if message.starts_with("invalid value") && message.contains("(expected Enum(") {
        result.code = "E012_INVALID_ENUM";
        let (tag, name) = if second.is_empty() {
            ("", first)
        } else {
            (first, second)
        };
        let expected = message
            .split_once("(expected Enum(")
            .and_then(|(_, value)| value.strip_suffix("))"));
        let values = property_kind(tag, name, tags)
            .into_iter()
            .chain(
                tags.iter()
                    .chain(BUILTIN_TAGS)
                    .filter_map(|tag| property_kind(tag.tag, name, tags)),
            )
            .find_map(|kind| match kind {
                PropType::Enum(values) if expected == Some(format!("{values:?}").as_str()) => {
                    Some(values)
                }
                _ => None,
            });
        enum_hint(result, subject, values.unwrap_or(&[]));
    } else if message.starts_with("unknown element") {
        result.code = "E022_UNKNOWN_TAG";
        result.fix =
            nearest(first, tags.iter().chain(BUILTIN_TAGS).map(|tag| tag.tag), 3).map(did_you_mean);
    } else if message.starts_with("invalid style selector") {
        result.code = "E030_INVALID_SELECTOR";
    } else if message.starts_with("expected ")
        || message.starts_with("unexpected ")
        || message.contains("KDL keyword")
    {
        result.code = "E010_SYNTAX";
    }
    if result.fix.is_none() {
        result.fix = suggested.map(did_you_mean);
    }
}

fn disallowed_selector(selector: &str) -> bool {
    let mut bracket = false;
    let mut quote = None;
    let mut previous = ' ';
    let mut space = false;
    for ch in selector.trim().chars() {
        if let Some(open) = quote {
            if ch == open {
                quote = None;
            }
        } else if bracket {
            match ch {
                ']' => bracket = false,
                '\'' | '"' => quote = Some(ch),
                _ => {}
            }
        } else if matches!(ch, '>' | '+' | '~') {
            return true;
        } else if ch == '[' {
            if space && !matches!(previous, '(' | ',') {
                return true;
            }
            bracket = true;
            space = false;
        } else if ch.is_whitespace() {
            space = true;
            continue;
        } else {
            if space && !matches!(previous, '(' | ',') && !matches!(ch, ')' | ',') {
                return true;
            }
            space = false;
        }
        previous = ch;
    }
    selector.contains("::before") || selector.contains("::after")
}

fn enum_hint(result: &mut Diagnostic, subject: &str, values: &[&str]) {
    // The compiler span usually covers the inline property, including its name and `=`.
    // Restrict auto-edits to a single bare or simply quoted literal value.
    let mut parts = tokens(subject).peekable();
    let mut value = None;
    while let Some(token) = parts.next() {
        if token.text.starts_with('/') {
            continue;
        }
        if let Some(eq) = parts.peek()
            && eq.text == "="
        {
            parts.next();
            continue;
        }
        if value.replace(token).is_some() {
            return;
        }
    }
    let Some(token) = value else {
        return;
    };
    let text = token.text;
    let bare = text
        .strip_prefix('"')
        .and_then(|text| text.strip_suffix('"'))
        .unwrap_or(text);
    if !bare
        .chars()
        .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return;
    }
    if bare == "bottom-left" {
        result.fix = Some("use `end` or `baseline`, depending on the intended alignment".into());
    }
    if bare == "no-wrap" && values.contains(&"nowrap") {
        result.fix = Some("use `nowrap`".into());
    }
    if let Some(best) = nearest(bare, values.iter().copied(), 1) {
        let replacement = if bare == text {
            best.to_owned()
        } else {
            format!("\"{best}\"")
        };
        mechanical(
            result,
            "E012_INVALID_ENUM",
            token.start,
            text.len(),
            replacement,
        );
    } else if result.fix.is_none() {
        result.fix = nearest(bare, values.iter().copied(), 3).map(did_you_mean);
    }
}

fn mechanical(
    result: &mut Diagnostic,
    code: &'static str,
    offset: usize,
    len: usize,
    replacement: String,
) {
    result.code = code;
    result.fix = Some(format!("use `{replacement}`"));
    if result.version.is_some() {
        let start = result.span.start + offset;
        result.edits.push(TextEdit {
            start,
            end: start + len,
            replacement,
        });
    }
}

fn hex_color(text: &str) -> bool {
    text.strip_prefix('#').is_some_and(|hex| {
        matches!(hex.len(), 6 | 8) && hex.bytes().all(|byte| byte.is_ascii_hexdigit())
    })
}

fn did_you_mean(name: &str) -> String {
    format!("did you mean `{name}`?")
}

fn property_names<'a>(
    tags: &'a [CustomTagSpec],
    tag: &'a str,
) -> impl Iterator<Item = &'static str> + 'a {
    GENERAL_PROPS
        .iter()
        .copied()
        .chain(
            tags.iter()
                .chain(BUILTIN_TAGS)
                .filter(move |spec| tag.is_empty() || spec.tag == tag)
                .flat_map(CustomTagSpec::properties),
        )
        .map(|spec| spec.name)
}

fn nearest<'a>(
    word: &str,
    candidates: impl Iterator<Item = &'a str>,
    limit: usize,
) -> Option<&'a str> {
    let mut best = None;
    let mut distance = limit + 1;
    for candidate in candidates.collect::<BTreeSet<_>>() {
        let current = edit_distance(word, candidate);
        if current < distance {
            distance = current;
            best = Some(candidate);
        } else if current == distance {
            best = None;
        }
    }
    best.filter(|_| distance > 0)
}

fn edit_distance(a: &str, b: &str) -> usize {
    let mut row: Vec<_> = (0..=b.chars().count()).collect();
    for (i, a) in a.chars().enumerate() {
        let mut diagonal = row[0];
        row[0] = i + 1;
        for (j, b) in b.chars().enumerate() {
            let above = row[j + 1];
            row[j + 1] = (row[j] + 1)
                .min(above + 1)
                .min(diagonal + usize::from(a != b));
            diagonal = above;
        }
    }
    row.last().copied().unwrap_or_default()
}

/// Applies only machine edits produced by diagnostics from the same source version.
pub fn apply_fixes(source: &Source, diagnostics: &[Diagnostic]) -> Result<Source, EditError> {
    let mut edits = Vec::new();
    for diagnostic in diagnostics
        .iter()
        .filter(|diagnostic| diagnostic.uri == source.uri() && !diagnostic.edits.is_empty())
    {
        if diagnostic.version.as_deref() != Some(source.version()) {
            return Err(EditError::Stale);
        }
        edits.extend_from_slice(&diagnostic.edits);
    }
    source.apply(source.version(), &edits)
}

/// Checks a resolved blueprint and uses the caller's provider for companion palettes.
pub fn check_blueprint(
    blueprint: &UiBlueprint,
    provider: &mut dyn AssetProvider,
    tags: &[CustomTagSpec],
) -> (Option<Arc<CompiledModule>>, Vec<Diagnostic>) {
    let uri = blueprint
        .source_snapshot(0)
        .and_then(|source| source.uri())
        .map_or("<source>", |uri| uri.as_str());
    let mut diagnostics = crate::lint::skin_contracts(blueprint, uri, tags);
    let compiled = match blueprint.clone().compile(tags) {
        Ok(compiled) => compiled,
        Err(error) => {
            diagnostics.extend(check_error(&error, uri, tags));
            return (None, diagnostics);
        }
    };
    let tokens = match palette_tokens(provider, blueprint) {
        Ok(tokens) => tokens,
        Err(error) => {
            diagnostics.push(*error);
            BTreeSet::new()
        }
    };
    let analysis = compiled.analyze_with_tokens(tokens.iter().map(String::as_str));
    diagnostics.extend(
        analysis
            .errors
            .iter()
            .flat_map(|error| check_error(error, uri, tags)),
    );
    diagnostics.extend(
        analysis
            .warnings
            .iter()
            .flat_map(|error| adapt(error, uri, tags, Severity::Warning)),
    );
    (Some(compiled), diagnostics)
}

fn palette_tokens(
    provider: &mut dyn AssetProvider,
    blueprint: &UiBlueprint,
) -> Result<BTreeSet<String>, Box<Diagnostic>> {
    use std::collections::BTreeMap;
    let mut cache = BTreeMap::<&str, BTreeSet<String>>::new();
    let mut tokens = BTreeSet::new();
    for dep in &blueprint.dependencies {
        let Some(package) = palette_package(&dep.uri) else {
            continue;
        };
        let names = match cache.entry(package) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                let [light, dark] = palette_uris(package);
                let light = palette(provider, &light)?;
                let dark = palette(provider, &dark)?;
                entry.insert(light.intersection(&dark).cloned().collect())
            }
        };
        tokens.extend(names.iter().map(|name| {
            if dep.namespace.is_empty() {
                format!("${name}")
            } else {
                format!("${}::{name}", dep.namespace)
            }
        }));
    }
    Ok(tokens)
}

pub(crate) fn palette_package(uri: &fret_data::asset::AssetUri) -> Option<&str> {
    uri.package_id()
        .filter(|package| matches!(*package, "@fret-ui/app" | "@fret-ui/studio"))
}

pub(crate) fn palette_uris(package: &str) -> [String; 2] {
    ["light", "dark"].map(|name| format!("{package}/themes/{name}.fret"))
}

fn palette(
    provider: &mut dyn AssetProvider,
    uri: &str,
) -> Result<BTreeSet<String>, Box<Diagnostic>> {
    let fail = |message| Box::new(Diagnostic::unresolved(uri, message));
    let bytes = match provider.fetch(uri) {
        AssetStatus::Ready { bytes, .. } => bytes,
        AssetStatus::NotFound => return Ok(BTreeSet::new()),
        AssetStatus::Pending => return Err(fail("waiting for palette".into())),
        AssetStatus::Error(error) => return Err(fail(error.to_string())),
    };
    let text = std::str::from_utf8(bytes.as_ref()).map_err(|error| fail(error.to_string()))?;
    let palette = parse_blueprint(text).map_err(|error| fail(error.to_string()))?;
    Ok(palette
        .declarations("tokens")
        .flat_map(|block| &block.children)
        .map(|token| token.tag.trim_start_matches('$').to_owned())
        .collect())
}
