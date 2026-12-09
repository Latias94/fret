use crate::TextRange;
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum DiagnosticCode {
    MissingHeader,
    InvalidHeader,
    RepeatedHeader,
    UnsupportedGrammarRevision,
    InvalidUtf8,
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
    ZeroWidthControlCharacter,
    ControlCharacter,
    ByteLimitExceeded,
    TokenLimitExceeded,
    ErrorLimitExceeded,
    InvalidDirective,
    InvalidDirectiveArguments,
    InvalidDirectiveTarget,
    ForbiddenSkinDirective,
    PublicExportHostBinding,
    WildcardLetPattern,
    DuplicateBinding,
    InvalidPositionalProperty,
    DefaultOnRequiredInout,
    InvalidIdentifier,
    DuplicateModifier,
    InvalidPrecision,
    InvalidEdit,
}
impl DiagnosticCode {
    /// The frozen specification's diagnostic identifier, when assigned.
    pub const fn spec_code(&self) -> Option<&'static str> {
        Some(match self {
            Self::InvalidColor => "E103",
            Self::InvalidNumberSuffix => "E104",
            Self::UnterminatedComment => "E105",
            Self::InvalidDirective => "E108",
            Self::PublicExportHostBinding => "E109",
            Self::WildcardLetPattern => "E206",
            Self::DuplicateBinding => "E207",
            Self::InvalidPositionalProperty => "E408",
            Self::DefaultOnRequiredInout => "E414",
            Self::ForbiddenSkinDirective => "E505",
            _ => return None,
        })
    }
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
    pub const fn spec_code(&self) -> Option<&'static str> {
        self.code.spec_code()
    }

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
