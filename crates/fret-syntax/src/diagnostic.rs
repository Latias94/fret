use crate::TextRange;
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DiagnosticCode {
    MissingHeader,
    InvalidNumberSuffix,
    InvalidColor,
    UnterminatedString,
    UnterminatedComment,
    InvalidEscape,
    UnexpectedToken,
    MissingExpression,
    MissingColon,
    ChainedComparison,
    InvalidSelector,
    DepthLimitExceeded,
    BareCarriageReturn,
    BidiControlCharacter,
    ByteLimitExceeded,
    TokenLimitExceeded,
    ErrorLimitExceeded,
    InvalidDirective,
    InvalidIdentifier,
    InvalidPrecision,
    InvalidEdit,
}
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Diagnostic {
    pub code: DiagnosticCode,
    pub range: TextRange,
    pub related: Vec<TextRange>,
    pub inferred: bool,
    pub message: String,
}
impl Diagnostic {
    pub(crate) fn new(code: DiagnosticCode, range: TextRange, message: impl Into<String>) -> Self {
        Self {
            code,
            range,
            related: Vec::new(),
            inferred: false,
            message: message.into(),
        }
    }
}
