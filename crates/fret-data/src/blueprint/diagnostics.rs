use std::{fmt, sync::Arc};

use smol_str::SmolStr;

use super::{SourceSnapshot, SourceSpan};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Diagnostic {
    pub span: SourceSpan,
    pub uri: Option<SmolStr>,
    pub line: usize,
    pub column: usize,
    pub snippet: SmolStr,
    pub message: String,
    pub suggestion: Option<SmolStr>,
    source: Arc<SourceSnapshot>,
}

impl Diagnostic {
    pub(crate) fn new(
        source: Arc<SourceSnapshot>,
        span: SourceSpan,
        message: String,
        suggestion: Option<SmolStr>,
    ) -> Self {
        let (line, column, snippet) = source.location(span.start);
        Self {
            span,
            uri: source.uri().map(|uri| uri.as_str().into()),
            line,
            column,
            snippet,
            message,
            suggestion,
            source,
        }
    }

    /// The exact source pinned by this diagnostic, even after subsequent saves.
    pub fn source(&self) -> &SourceSnapshot {
        &self.source
    }

    /// Formats the canonical file name and one-based Unicode scalar coordinates.
    pub fn location(&self) -> impl fmt::Display + '_ {
        DiagnosticLocation(self)
    }
}

struct DiagnosticLocation<'a>(&'a Diagnostic);

impl fmt::Display for DiagnosticLocation<'_> {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        let diagnostic = self.0;
        write!(
            output,
            "{}:{}:{}",
            diagnostic.uri.as_deref().unwrap_or("<source>"),
            diagnostic.line,
            diagnostic.column,
        )
    }
}

impl fmt::Display for Diagnostic {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(output, "{}: {}", self.location(), self.message)?;
        if let Some(suggestion) = &self.suggestion {
            write!(output, "; did you mean `{suggestion}`?")?;
        }
        let column = self.column.min(self.snippet.chars().count() + 1);
        write!(output, "\n{}\n{caret:>column$}", self.snippet, caret = '^')
    }
}

#[derive(Debug)]
pub struct BlueprintError {
    pub span: SourceSpan,
    pub message: String,
    pub diagnostics: Vec<Diagnostic>,
    pub(crate) control: Option<Box<crate::schema::ControlAttachError>>,
}

impl BlueprintError {
    pub fn new(span: SourceSpan, message: impl Into<String>) -> Self {
        Self {
            span,
            message: message.into(),
            diagnostics: Vec::new(),
            control: None,
        }
    }

    pub fn control_attachment(&self) -> Option<crate::schema::ControlAttachError> {
        self.control.as_deref().copied()
    }

    pub(crate) fn with_source(mut self, source: Arc<SourceSnapshot>) -> Self {
        self.diagnostics.push(Diagnostic::new(
            source,
            self.span,
            self.message.clone(),
            None,
        ));
        self
    }
}

impl From<crate::schema::ControlAttachError> for BlueprintError {
    fn from(error: crate::schema::ControlAttachError) -> Self {
        let mut diagnostic = Self::new(error.span, error.to_string());
        diagnostic.control = Some(Box::new(error));
        diagnostic
    }
}

impl std::error::Error for BlueprintError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        self.control.as_deref().map(|error| error as _)
    }
}

impl fmt::Display for BlueprintError {
    fn fmt(&self, output: &mut fmt::Formatter<'_>) -> fmt::Result {
        if self.diagnostics.is_empty() {
            return write!(output, "{} ({:?})", self.message, self.span);
        }
        for (index, diagnostic) in self.diagnostics.iter().enumerate() {
            if index != 0 {
                writeln!(output)?;
            }
            write!(output, "{diagnostic}")?;
        }
        Ok(())
    }
}
