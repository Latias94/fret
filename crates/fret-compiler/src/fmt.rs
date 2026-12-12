//! Lossless source formatting for `@fret(1)` modules.
#![forbid(unsafe_code)]
#![warn(missing_docs, missing_debug_implementations)]
#![deny(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

mod layout;

use std::fmt;

use fret_syntax::{DiagnosticCode, GreenElement, GreenNode, ParseLimits, SyntaxKind as K, parse};

use crate::{FillSyntaxError, ModuleSyntaxDiagnostic, module_syntax_diagnostics};
use layout::Layout;

/// The maximum supported number of spaces per indentation level.
pub const MAX_INDENT_WIDTH: usize = 32;

/// Layout settings for a single formatting operation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FormatOptions {
    /// Target line width in Unicode scalar values. Indivisible syntax can exceed it.
    pub line_width: usize,
    /// Spaces per indentation level, from zero through [`MAX_INDENT_WIDTH`].
    pub indent_width: usize,
}

impl Default for FormatOptions {
    fn default() -> Self {
        Self {
            line_width: 100,
            indent_width: 4,
        }
    }
}

/// A replacement against the original source, addressed in UTF-8 bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TextEdit {
    /// Inclusive start byte offset.
    pub start: u32,
    /// Exclusive end byte offset. Equal to `start` for an insertion.
    pub end: u32,
    /// Text to insert in place of the range.
    pub replacement: String,
}

/// A source or layout that could not be formatted losslessly.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FormatError {
    /// The CST does not reproduce the input bytes.
    LosslessPrint,
    /// The parser reported a syntax diagnostic.
    InvalidSyntax(DiagnosticCode),
    /// A fill binder list violates the source contract.
    InvalidFill(FillSyntaxError),
    /// The formatted output does not parse to the same normalized CST.
    ChangedSyntax,
    /// A second formatting pass produced different output.
    UnstableLayout,
    /// The indentation exceeds [`MAX_INDENT_WIDTH`].
    IndentLimit,
    /// The source or formatted output exceeds the parser's resource budget.
    OutputLimit,
}

impl fmt::Display for FormatError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::LosslessPrint => f.write_str("the CST does not cover the source bytes"),
            Self::InvalidSyntax(code) => write!(f, "source has a syntax error ({code:?})"),
            Self::InvalidFill(error) => f.write_str(error.message()),
            Self::ChangedSyntax => f.write_str("formatting changed the normalized CST"),
            Self::UnstableLayout => f.write_str("formatting did not reach a stable layout"),
            Self::IndentLimit => write!(f, "indent width exceeds {MAX_INDENT_WIDTH} spaces"),
            Self::OutputLimit => f.write_str("formatting exceeds the Fret parser's source budget"),
        }
    }
}

impl std::error::Error for FormatError {}

/// Format a module using the default layout settings.
pub fn format_source(source: &str) -> Result<String, FormatError> {
    format_source_with_options(source, FormatOptions::default())
}

/// Format a module and verify syntax equivalence and exact idempotency.
/// Modules with an unknown grammar revision are returned byte for byte.
pub fn format_source_with_options(
    source: &str,
    options: FormatOptions,
) -> Result<String, FormatError> {
    Ok(verified_format(source, options, false)?.text)
}

/// Return sorted, disjoint byte edits using the default layout settings.
pub fn format_edits(source: &str) -> Result<Vec<TextEdit>, FormatError> {
    format_edits_with_options(source, FormatOptions::default())
}

/// Return sorted, disjoint byte edits that reconstruct the verified output.
/// Edits leave token and comment bytes in place, with the exception of optional
/// trailing commas and a revision header moved ahead of leading trivia.
pub fn format_edits_with_options(
    source: &str,
    options: FormatOptions,
) -> Result<Vec<TextEdit>, FormatError> {
    Ok(verified_format(source, options, true)?.edits)
}

struct Printed {
    text: String,
    edits: Vec<TextEdit>,
}

fn verified_format(
    source: &str,
    options: FormatOptions,
    with_edits: bool,
) -> Result<Printed, FormatError> {
    if options.indent_width > MAX_INDENT_WIDTH {
        return Err(FormatError::IndentLimit);
    }
    let max_bytes = ParseLimits::default().max_bytes as usize;
    if source.len() > max_bytes {
        return Err(FormatError::OutputLimit);
    }
    let original = parse(source);
    let unknown_revision = original.revision().is_some_and(|revision| revision != "1");
    if unknown_revision {
        if original.diagnostics().iter().any(|diagnostic| {
            matches!(
                diagnostic.code,
                DiagnosticCode::ByteLimitExceeded
                    | DiagnosticCode::TokenLimitExceeded
                    | DiagnosticCode::ErrorLimitExceeded
                    | DiagnosticCode::DepthLimitExceeded
                    | DiagnosticCode::InvalidNumberSuffix
                    | DiagnosticCode::InvalidColor
                    | DiagnosticCode::UnterminatedString
                    | DiagnosticCode::UnterminatedComment
                    | DiagnosticCode::InvalidEscape
                    | DiagnosticCode::BareCarriageReturn
                    | DiagnosticCode::BidiControlCharacter
                    | DiagnosticCode::ZeroWidthControlCharacter
                    | DiagnosticCode::ControlCharacter
            )
        }) {
            let diagnostic = original
                .diagnostics()
                .iter()
                .find(|diagnostic| {
                    !matches!(
                        diagnostic.code,
                        DiagnosticCode::UnsupportedGrammarRevision
                            | DiagnosticCode::UnexpectedToken
                    )
                })
                .map_or(DiagnosticCode::UnexpectedToken, |diagnostic| {
                    diagnostic.code
                });
            return Err(FormatError::InvalidSyntax(diagnostic));
        }
        return Ok(Printed {
            text: source.to_owned(),
            edits: Vec::new(),
        });
    }
    if let Some(diagnostic) = module_syntax_diagnostics(&original).into_iter().next() {
        return Err(match diagnostic {
            ModuleSyntaxDiagnostic::Parser(diagnostic) => {
                FormatError::InvalidSyntax(diagnostic.code)
            }
            ModuleSyntaxDiagnostic::Fill { error, .. } => FormatError::InvalidFill(error),
        });
    }
    if original.lossless_print() != source {
        return Err(FormatError::LosslessPrint);
    }
    let original_root = original.root();
    let original_layout = Layout::new(source, original_root.green())?;
    let printed = original_layout.print(options, with_edits, max_bytes)?;
    let candidate = parse(&printed.text);
    if candidate.diagnostics().iter().any(|d| {
        matches!(
            d.code,
            DiagnosticCode::ByteLimitExceeded | DiagnosticCode::TokenLimitExceeded
        )
    }) {
        return Err(FormatError::OutputLimit);
    }
    if !candidate.is_ok() {
        return Err(FormatError::ChangedSyntax);
    }
    if candidate.lossless_print() != printed.text {
        return Err(FormatError::LosslessPrint);
    }
    let candidate_root = candidate.root();
    let candidate_layout = Layout::new(&printed.text, candidate_root.green())?;
    if !original_layout.anchors().eq(candidate_layout.anchors())
        || !same_structure(
            &original_layout,
            original_root.green(),
            &candidate_layout,
            candidate_root.green(),
        )
    {
        return Err(FormatError::ChangedSyntax);
    }
    if candidate_layout.print(options, false, max_bytes)?.text != printed.text {
        return Err(FormatError::UnstableLayout);
    }
    Ok(printed)
}

#[derive(PartialEq, Eq)]
enum Event<'a> {
    Enter(K),
    Leave,
    Token(K, &'a str),
}

fn syntax_events<'a>(
    root: &'a GreenNode,
    source: &'a str,
    commas: impl Iterator<Item = usize> + 'a,
) -> impl Iterator<Item = Event<'a>> + 'a {
    let mut root_kind = Some(root.kind());
    let mut stack = vec![root.children().iter()];
    let mut offset = 0;
    let mut commas = commas.peekable();
    std::iter::from_fn(move || {
        if let Some(kind) = root_kind.take() {
            return Some(Event::Enter(kind));
        }
        loop {
            match stack.last_mut()?.next() {
                Some(GreenElement::Node(node)) => {
                    stack.push(node.children().iter());
                    return Some(Event::Enter(node.kind()));
                }
                Some(GreenElement::Token(token)) => {
                    let start = offset;
                    offset += token.width as usize;
                    if token.kind.is_trivia() {
                        continue;
                    }
                    if commas.next_if_eq(&start).is_some() {
                        continue;
                    }
                    return Some(Event::Token(token.kind, source.get(start..offset)?));
                }
                None => {
                    stack.pop();
                    return Some(Event::Leave);
                }
            }
        }
    })
}

fn same_structure(left: &Layout<'_>, lhs: &GreenNode, right: &Layout<'_>, rhs: &GreenNode) -> bool {
    syntax_events(lhs, left.source(), left.trailing_commas()).eq(syntax_events(
        rhs,
        right.source(),
        right.trailing_commas(),
    ))
}
