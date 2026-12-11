use std::{collections::BTreeMap, fmt, sync::Arc};

use fret_data::{
    BlueprintError, UiBlueprint,
    asset::AssetProvider,
    patch::{CompiledModule, CustomTagSpec},
};
use serde::{Deserialize, Serialize};

use crate::{ByteSpan, EditError, Source, TextEdit};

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
        snapshot: Option<&fret_data::SourceSnapshot>,
        span: fret_data::SourceSpan,
        uri: &str,
        message: &str,
    ) -> Self {
        Self {
            uri: snapshot
                .and_then(fret_data::SourceSnapshot::uri)
                .map_or(uri, |uri| uri.as_str())
                .to_owned(),
            span: span.into(),
            message: message.to_owned(),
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
    pub(crate) fn at_source(
        source: &Source,
        span: ByteSpan,
        code: &'static str,
        message: String,
    ) -> Self {
        let mut result = Self::new(
            source.uri(),
            Some(source.version().to_owned()),
            span,
            message,
            Severity::Error,
        );
        result.code = code;
        result.locate(source);
        result
    }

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
        serde_json::to_string(diagnostics)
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

    pub(crate) fn from_compiler(
        diagnostic: fret_compiler::CompilerDiagnostic,
        uri: &str,
        source: Option<&Source>,
    ) -> Self {
        let severity = match diagnostic.severity {
            fret_compiler::Severity::Error => Severity::Error,
            fret_compiler::Severity::Warning => Severity::Warning,
        };
        let span = diagnostic
            .span
            .map_or(ByteSpan::default(), |(start, end)| ByteSpan {
                start: start as usize,
                end: end as usize,
            });
        let mut result = Self::new(
            uri,
            source.map(|source| source.version().to_owned()),
            span,
            diagnostic.message,
            severity,
        );
        result.set_compiler_code(&diagnostic.code);
        if let Some(source) = source {
            result.locate(source);
        }
        result
    }

    fn set_compiler_code(&mut self, code: &str) -> bool {
        if code == "deprecated" {
            self.mark_deprecated();
            return true;
        }
        self.code = compiler_code(code);
        self.code != "E000_COMPILER"
    }

    fn locate(&mut self, source: &Source) {
        if let Some(prefix) = source.text().get(..self.span.start) {
            self.line = prefix.bytes().filter(|&byte| byte == b'\n').count() + 1;
            let line = prefix.rsplit('\n').next().unwrap_or_default();
            self.column = line.chars().count() + 1;
            let suffix = &source.text()[self.span.start..];
            self.snippet = Some(format!(
                "{line}{}",
                suffix.lines().next().unwrap_or_default()
            ));
        }
    }
}

pub(crate) fn compiler_code(code: &str) -> &'static str {
    const CODES: &[&str] = &[
        "E101", "E102", "E103", "E104", "E105", "E108", "E109", "E201", "E202", "E204", "E205",
        "E206", "E207", "E210", "E211", "E212", "E213", "E214", "E215", "E216", "E301", "E309",
        "E407", "E408", "E409", "E410", "E411", "E412", "E413", "E414", "E415", "E416", "E417",
        "E501", "E504", "E505", "E506", "E507", "E601", "E602", "E603", "E604", "E605", "E606",
        "E607", "E608", "E609", "E610", "E611", "E612", "E613", "E614", "E615", "E616", "W601",
        "W602", "W603",
    ];
    CODES
        .iter()
        .copied()
        .find(|&known| known == code)
        .or_else(|| fret_compiler::find_lint_rule(code).map(|rule| rule.name))
        .unwrap_or("E000_COMPILER")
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
pub fn check_error(error: &BlueprintError, uri: &str, _tags: &[CustomTagSpec]) -> Vec<Diagnostic> {
    check_error_with_file_uris(error, uri, &BTreeMap::new())
}

/// Resolves file IDs for package-compiled snapshots that carry no embedded URI.
pub fn check_error_with_file_uris(
    error: &BlueprintError,
    uri: &str,
    file_uris: &BTreeMap<u32, &str>,
) -> Vec<Diagnostic> {
    if error.diagnostics.is_empty() {
        let uri = file_uris.get(&error.span.file_id).copied().unwrap_or(uri);
        let mut result = Diagnostic::unresolved(uri, &error.message);
        result.span = error.span.into();
        apply_code_prefix(&mut result);
        return vec![result];
    }
    error
        .diagnostics
        .iter()
        .map(|diagnostic| {
            let uri = file_uris
                .get(&diagnostic.span.file_id)
                .copied()
                .unwrap_or(uri);
            adapt_source(diagnostic, uri, Severity::Error)
        })
        .collect()
}

fn adapt_source(diagnostic: &fret_data::Diagnostic, uri: &str, severity: Severity) -> Diagnostic {
    let mut result = Diagnostic::new(
        diagnostic.uri.as_deref().unwrap_or(uri),
        Some(crate::sha256(diagnostic.source().bytes())),
        diagnostic.span.into(),
        diagnostic.message.clone(),
        severity,
    );
    result.line = diagnostic.line;
    result.column = diagnostic.column;
    result.snippet = Some(diagnostic.snippet.to_string());
    apply_code_prefix(&mut result);
    result
}

fn apply_code_prefix(result: &mut Diagnostic) {
    let Some((prefix, message)) = result.message.split_once(": ") else {
        return;
    };
    let prefix = prefix.to_owned();
    let message = message.to_owned();
    if result.set_compiler_code(&prefix) {
        result.message = message;
    }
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

/// Validates the compiled source bundle against the host's tag set.
pub fn check_blueprint(
    blueprint: &UiBlueprint,
    _provider: &mut dyn AssetProvider,
    tags: &[CustomTagSpec],
) -> (Option<Arc<CompiledModule>>, Vec<Diagnostic>) {
    let uri = blueprint
        .source_snapshot(0)
        .and_then(|source| source.uri())
        .map_or("<source>", |uri| uri.as_str());
    match blueprint.clone().compile(tags) {
        Ok(module) => {
            let diagnostics = module
                .type_graph()
                .warnings()
                .iter()
                .map(|warning| adapt_source(warning, uri, Severity::Warning))
                .collect();
            (Some(module), diagnostics)
        }
        Err(error) => (None, check_error(&error, uri, tags)),
    }
}
