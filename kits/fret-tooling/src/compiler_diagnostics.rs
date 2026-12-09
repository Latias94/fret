use std::{
    collections::{BTreeMap, BTreeSet},
    fmt,
    sync::Arc,
};

use fret_data::{
    BlueprintError, SourceSnapshot, SourceSpan, UiBlueprint,
    asset::{AssetProvider, AssetStatus, AssetUri, Visibility},
    parse_blueprint,
    patch::{CompiledModule, CustomTagSpec},
    schema::{BUILTIN_TAGS, GENERAL_PROPS, PropType, property_kind},
};
use serde::{Deserialize, Serialize};

use crate::lint::SkinChecks;
use crate::{ByteSpan, EditError, Source, TextEdit, sha256};

mod craft;
mod externs;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Severity {
    Error,
    Warning,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum DiagnosticTag {
    Deprecated,
}

#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
pub struct RelatedSpan {
    pub uri: String,
    pub span: ByteSpan,
    pub message: String,
}

impl RelatedSpan {
    pub(crate) fn at(
        snapshot: Option<&SourceSnapshot>,
        span: SourceSpan,
        uri: &str,
        message: impl Into<String>,
    ) -> Self {
        Self {
            uri: source_uri(snapshot, uri).into(),
            span: span.into(),
            message: message.into(),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Applicability {
    MachineApplicable,
    MaybeIncorrect,
    HasPlaceholders,
    Unspecified,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Diagnostic {
    pub severity: Severity,
    pub code: &'static str,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<DiagnosticTag>,
    pub uri: String,
    pub version: Option<String>,
    pub span: ByteSpan,
    pub message: String,
    pub fix: Option<String>,
    #[serde(skip)]
    help_only: bool,
    pub edits: Vec<TextEdit>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub related_spans: Vec<RelatedSpan>,
    #[serde(skip)]
    related_source_versions: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub applicability: Option<Applicability>,
    #[serde(skip)]
    pub line: usize,
    #[serde(skip)]
    pub column: usize,
    #[serde(skip)]
    snippet: Option<String>,
}

impl Diagnostic {
    pub fn deprecated_usage(uri: &str, version: &str, span: ByteSpan, message: String) -> Self {
        let mut diagnostic = Self::new(
            uri,
            Some(version.to_owned()),
            span,
            message,
            Severity::Warning,
        );
        diagnostic.mark_deprecated();
        diagnostic
    }

    fn mark_deprecated(&mut self) {
        self.code = "W002_DEPRECATED";
        self.tags.push(DiagnosticTag::Deprecated);
    }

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
        let label = if self.help().is_some() { "help" } else { "fix" };
        let fix = self
            .fix
            .as_deref()
            .map_or_else(String::new, |fix| format!(" | {label}: {}", one_line(fix)));
        let uri = self.uri.replace(char::is_control, "");
        format!(
            "{uri}:{}:{} [{code}] {message}{fix}",
            self.line, self.column
        )
    }

    pub fn render_json(diagnostics: &[Self]) -> serde_json::Result<String> {
        serde_json::to_string_pretty(diagnostics)
    }

    /// Guidance for authoring decisions that have no mechanical edit.
    pub fn help(&self) -> Option<&str> {
        self.fix
            .as_deref()
            .filter(|_| self.help_only && self.edits.is_empty())
    }

    pub(crate) fn set_help(&mut self, help: String) {
        self.fix = Some(help);
        self.help_only = true;
    }

    /// Content revision for resolving a related span against the corresponding source.
    pub fn related_span_version(&self, related: &RelatedSpan) -> Option<&str> {
        if related.uri == self.uri {
            self.version.as_deref()
        } else {
            self.related_source_versions
                .get(&related.uri)
                .map(String::as_str)
        }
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
            tags: Vec::new(),
            uri: uri.into(),
            version,
            span,
            message,
            fix: None,
            help_only: false,
            edits: Vec::new(),
            related_spans: Vec::new(),
            related_source_versions: BTreeMap::new(),
            applicability: None,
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
        Self::warning_at(
            blueprint.source_snapshot(span.file_id),
            span,
            uri,
            code,
            message,
            fix,
        )
    }

    pub(crate) fn warning_at(
        snapshot: Option<&SourceSnapshot>,
        span: SourceSpan,
        uri: &str,
        code: &'static str,
        message: String,
        fix: String,
    ) -> Self {
        let source = snapshot.map(|source| source.bytes());
        let mut result = Self::new(
            source_uri(snapshot, uri),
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

fn source_uri<'a>(snapshot: Option<&'a SourceSnapshot>, fallback: &'a str) -> &'a str {
    snapshot
        .and_then(SourceSnapshot::uri)
        .map_or(fallback, |uri| uri.as_str())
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
    let mut diagnostics = adapt(error, uri, tags, Severity::Error);
    craft::link_related(error, &mut diagnostics);
    diagnostics.extend(crate::lint::rejected_duplicate_parts(error, uri));
    diagnostics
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
        classify(&mut result, None, "", None, tags);
        return vec![result];
    }
    error
        .diagnostics
        .iter()
        .map(|diagnostic| adapt_source(diagnostic, uri, tags, severity))
        .collect()
}

fn adapt_source(
    diagnostic: &fret_data::Diagnostic,
    uri: &str,
    tags: &[CustomTagSpec],
    severity: Severity,
) -> Diagnostic {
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
    let source = std::str::from_utf8(source).ok();
    let subject = source
        .and_then(|text| text.get(result.span.start..result.span.end))
        .unwrap_or_default();
    classify(
        &mut result,
        source,
        subject,
        diagnostic.suggestion.as_deref(),
        tags,
    );
    if let Some(source) = source {
        craft::decorate(
            &mut result,
            source,
            subject,
            diagnostic.suggestion.as_deref(),
        );
    }
    result
}

fn classify(
    result: &mut Diagnostic,
    source: Option<&str>,
    subject: &str,
    suggested: Option<&str>,
    tags: &[CustomTagSpec],
) {
    let message = result.message.clone();
    let mut names = message.split('`').skip(1).step_by(2);
    let first = names.next().unwrap_or_default();
    let second = names.next().unwrap_or_default();
    if result.severity == Severity::Warning {
        // TypeGraph currently carries diagnostic text and source provenance.
        let deprecated = message
            .strip_prefix('`')
            .and_then(|message| message.split_once("` is deprecated"))
            .is_some_and(|(_, tail)| {
                tail.is_empty() || tail.starts_with(':') || tail.starts_with(" since ")
            });
        if deprecated {
            result.mark_deprecated();
        } else {
            result.code = "W001_ANALYSIS";
        }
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
                Some("use `pointer-filter` (for example `pointer-filter: \"ignore-tree\"`)".into())
            }
            "overflow" if subject.contains("hidden") || message.contains("style") => {
                Some("use `clip-children: true`".into())
            }
            "overflow" | "overflow-x" | "overflow-y" => {
                Some("use `clip-children: true` or a `scroll_view` with `scroll-axis`".into())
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
        enum_hint(result, source, subject, values.unwrap_or(&[]));
    } else if message.starts_with("unknown element") {
        result.code = "E022_UNKNOWN_TAG";
        result.fix =
            nearest(first, tags.iter().chain(BUILTIN_TAGS).map(|tag| tag.tag), 3).map(did_you_mean);
    } else if message.starts_with("invalid style selector") {
        result.code = "E030_INVALID_SELECTOR";
    } else if message.starts_with("expected ") || message.starts_with("unexpected ") {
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

fn enum_hint(result: &mut Diagnostic, source: Option<&str>, subject: &str, values: &[&str]) {
    use crate::semantic::{
        bytes,
        index::{direct_tokens, enclosing_node},
    };
    use fret_syntax::SyntaxKind as K;

    let text = subject.trim();
    let offset = subject.len() - subject.trim_start().len();
    let bare = text
        .strip_prefix('"')
        .and_then(|text| text.strip_suffix('"'))
        .unwrap_or(text);
    if bare == "bottom-left" && values.contains(&"end") && values.contains(&"baseline") {
        result.set_help("use `end` or `baseline`, depending on the intended alignment".into());
        return;
    }
    result.set_help("Use one of the listed quoted keywords".into());
    let Some(best) = crate::diagnostics::unique_typo(bare, values.iter().copied()) else {
        return;
    };
    result.set_help(did_you_mean(best));
    if bare != text
        && bare
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
        && let Some(source) = source
    {
        let start = result.span.start + offset;
        let span = ByteSpan {
            start,
            end: start + text.len(),
        };
        let root = fret_syntax::parse(source).root();
        if enclosing_node(&root, span, |node| node.kind() == K::LiteralExpr)
            .and_then(|node| direct_tokens(&node).next())
            .is_some_and(|token| token.kind() == K::String && bytes(token.range()) == span)
        {
            mechanical(
                result,
                "E012_INVALID_ENUM",
                offset,
                text.len(),
                format!("\"{best}\""),
            );
        }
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
    result.help_only = false;
    if result.version.is_some() {
        let start = result.span.start + offset;
        result.edits.push(TextEdit {
            start,
            end: start + len,
            replacement,
        });
        result.applicability = Some(Applicability::MachineApplicable);
    }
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
    for diagnostic in diagnostics.iter().filter(|diagnostic| {
        diagnostic.uri == source.uri()
            && !diagnostic.edits.is_empty()
            && matches!(
                diagnostic.applicability,
                None | Some(Applicability::MachineApplicable)
            )
    }) {
        if diagnostic.version.as_deref() != Some(source.version()) {
            return Err(EditError::Stale);
        }
        edits.extend_from_slice(&diagnostic.edits);
    }
    edits.sort_unstable_by(|a, b| {
        (a.start, a.end, &a.replacement).cmp(&(b.start, b.end, &b.replacement))
    });
    edits.dedup();
    source.apply(source.version(), &edits)
}

/// Checks a resolved blueprint and uses the caller's provider for companion palettes.
pub fn check_blueprint(
    blueprint: &UiBlueprint,
    provider: &mut dyn AssetProvider,
    tags: &[CustomTagSpec],
) -> (Option<Arc<CompiledModule>>, Vec<Diagnostic>) {
    let mut checks = BlueprintChecks::default();
    let (compiled, mut diagnostics) = checks.check(blueprint, provider, tags);
    diagnostics.extend(checks.finish());
    (compiled, diagnostics)
}

/// Checks linked entry points that may project the same authored nodes.
#[derive(Debug, Default)]
pub struct BlueprintChecks<'a> {
    skins: SkinChecks<'a>,
    library_palettes: bool,
}

impl<'a> BlueprintChecks<'a> {
    /// Checks standalone package modules using the provider's palette catalog
    /// and allowing implicit host reads. Use the default for entry point validation.
    pub fn with_library_palettes() -> Self {
        Self {
            library_palettes: true,
            ..Self::default()
        }
    }

    /// Checks one entry point and defers diagnostics that depend on its projections.
    pub fn check(
        &mut self,
        blueprint: &'a UiBlueprint,
        provider: &mut dyn AssetProvider,
        tags: &[CustomTagSpec],
    ) -> (Option<Arc<CompiledModule>>, Vec<Diagnostic>) {
        check_blueprint_diagnostics(
            blueprint,
            provider,
            tags,
            &mut self.skins,
            self.library_palettes,
        )
    }

    /// Emits deferred diagnostics after all entry points have been checked.
    pub fn finish(self) -> Vec<Diagnostic> {
        self.skins.diagnostics()
    }
}

fn check_blueprint_diagnostics<'a>(
    blueprint: &'a UiBlueprint,
    provider: &mut dyn AssetProvider,
    tags: &[CustomTagSpec],
    skins: &mut SkinChecks<'a>,
    library_palettes: bool,
) -> (Option<Arc<CompiledModule>>, Vec<Diagnostic>) {
    let uri = blueprint
        .source_snapshot(0)
        .and_then(|source| source.uri())
        .map_or("<source>", |uri| uri.as_str());
    let mut skin_contracts = |palettes: &Palettes, types| {
        let mut diagnostics = skins.check(blueprint, uri, tags, palettes, types);
        diagnostics.extend(story_identity_conflicts(blueprint, uri));
        pin_related_sources(blueprint, &mut diagnostics);
        diagnostics
    };
    let compiled = match blueprint.clone().compile(tags) {
        Ok(compiled) => compiled,
        Err(error) => {
            let mut diagnostics = skin_contracts(&Palettes::new(), None);
            diagnostics.extend(check_error(&error, uri, tags));
            return (None, diagnostics);
        }
    };
    let (palettes, palette_error) = match load_palettes(provider, blueprint) {
        Ok(palettes) => (palettes, None),
        Err(error) => (Palettes::new(), Some(*error)),
    };
    let mut diagnostics = skin_contracts(&palettes, Some(compiled.type_graph()));
    diagnostics.extend(palette_error);
    let mut analysis = compiled.analyze();
    if library_palettes
        && let Some(package) = blueprint
            .dependencies
            .first()
            .and_then(|dep| dep.uri.package_id())
        && !palettes.contains_key(package)
    {
        match library_palette_tokens(provider, package) {
            Ok(tokens) => analysis.errors.retain(|error| {
                let role = error
                    .message
                    .strip_prefix("undefined token `")
                    .and_then(|rest| rest.strip_suffix('`'));
                let same_package = blueprint
                    .dependencies
                    .get(error.span.file_id as usize)
                    .is_some_and(|dep| dep.uri.package_id() == Some(package));
                !same_package || role.is_none_or(|role| !tokens.contains(role))
            }),
            Err(error) => diagnostics.push(*error),
        }
    }
    diagnostics.extend(
        analysis
            .errors
            .iter()
            .flat_map(|error| check_error(error, uri, tags)),
    );
    diagnostics.extend(
        compiled
            .type_graph()
            .warnings()
            .iter()
            .map(|warning| adapt_source(warning, uri, tags, Severity::Warning)),
    );
    diagnostics.extend(
        analysis
            .warnings
            .iter()
            .flat_map(|error| adapt(error, uri, tags, Severity::Warning)),
    );
    diagnostics.extend(externs::undeclared(&compiled, uri, tags, library_palettes));
    let mut warnings = BTreeSet::new();
    diagnostics.retain(|item| {
        item.severity != Severity::Warning
            || warnings.insert((
                item.uri.clone(),
                item.span,
                item.code,
                item.message.clone(),
                item.related_spans.clone(),
            ))
    });
    (Some(compiled), diagnostics)
}

fn story_identity_conflicts(
    blueprint: &UiBlueprint,
    uri: &str,
) -> impl Iterator<Item = Diagnostic> {
    use crate::stories::{StoryError, parse_story_header};

    blueprint
        .source_snapshots
        .iter()
        .enumerate()
        .filter_map(move |(file_id, snapshot)| {
            let source = std::str::from_utf8(snapshot.bytes()).ok()?;
            let Err(error @ StoryError::ConflictingId { span, .. }) = parse_story_header(source)
            else {
                return None;
            };
            let mut issue = Diagnostic::warning_at(
                Some(snapshot),
                SourceSpan {
                    file_id: file_id as u32,
                    ..span
                },
                uri,
                "E043_STORY_ID_CONFLICT",
                error.to_string(),
                "Remove the legacy header's `id` field or make it match `@story`".into(),
            );
            issue.severity = Severity::Error;
            Some(issue)
        })
}

fn pin_related_sources(blueprint: &UiBlueprint, diagnostics: &mut [Diagnostic]) {
    let mut needed: BTreeSet<_> = diagnostics
        .iter()
        .flat_map(|issue| {
            issue
                .related_spans
                .iter()
                .filter_map(|related| (related.uri != issue.uri).then_some(related.uri.as_str()))
        })
        .collect();
    if needed.is_empty() {
        return;
    }
    let mut revisions = BTreeMap::new();
    for snapshot in &blueprint.source_snapshots {
        if let Some(uri) = snapshot.uri().map(|uri| uri.as_str())
            && needed.remove(uri)
        {
            revisions.insert(uri, sha256(snapshot.bytes()));
        }
    }
    for issue in diagnostics {
        for related in &issue.related_spans {
            if related.uri != issue.uri
                && let Some(version) = revisions.get(related.uri.as_str())
            {
                issue
                    .related_source_versions
                    .insert(related.uri.clone(), version.clone());
            }
        }
    }
}

pub(crate) type Palettes = BTreeMap<String, Vec<UiBlueprint>>;

fn load_palettes(
    provider: &mut dyn AssetProvider,
    blueprint: &UiBlueprint,
) -> Result<Palettes, Box<Diagnostic>> {
    let mut palettes = Palettes::new();
    for (uri, scope) in blueprint.companion_palette_sources() {
        palettes
            .entry(scope.to_owned())
            .or_default()
            .push(palette(provider, uri.as_str())?);
    }
    Ok(palettes)
}

fn library_palette_tokens(
    provider: &mut dyn AssetProvider,
    package: &str,
) -> Result<BTreeSet<String>, Box<Diagnostic>> {
    let mut candidates = provider.companion_palette_candidates(package);
    candidates.sort_unstable();
    candidates.dedup();
    let mut names = BTreeSet::new();
    for uri in candidates
        .iter()
        .filter(|uri| uri.package_id() == Some(package))
    {
        let palette = palette(provider, uri.as_str())?;
        names.extend(
            palette
                .declarations("tokens")
                .flat_map(|block| &block.children)
                .filter(|token| token.visibility() == Visibility::Public)
                .map(|token| token.tag.to_string()),
        );
    }
    Ok(names)
}

pub(crate) fn palette_for<'a, T>(
    uri: &AssetUri,
    mut lookup: impl FnMut(&str) -> Option<&'a T>,
) -> Option<&'a T> {
    if let Some(package) = uri.package_id() {
        return lookup(package);
    }
    if let Some((scheme, path)) = uri.as_str().split_once("://") {
        return lookup(&format!("{scheme}://{}", path.split('/').next()?));
    }
    std::iter::successors(Some(uri.as_str()), |path| {
        (!path.is_empty()).then(|| path.rsplit_once('/').map_or("", |(parent, _)| parent))
    })
    .find_map(lookup)
}

fn palette(provider: &mut dyn AssetProvider, uri: &str) -> Result<UiBlueprint, Box<Diagnostic>> {
    let fail = |message| Box::new(Diagnostic::unresolved(uri, message));
    let bytes = match provider.fetch(uri) {
        AssetStatus::Ready { bytes, .. } => bytes,
        AssetStatus::NotFound => return Ok(UiBlueprint::default()),
        AssetStatus::Pending => return Err(fail("waiting for palette".into())),
        AssetStatus::Error(error) => return Err(fail(error.to_string())),
    };
    let text = std::str::from_utf8(bytes.as_ref()).map_err(|error| fail(error.to_string()))?;
    parse_blueprint(text).map_err(|error| fail(error.to_string()))
}
