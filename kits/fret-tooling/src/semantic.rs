//! Source-backed Fret indexing, language assistance and rename planning.

mod assist;
pub(crate) mod index;
mod module_scope;
mod projection;
mod rename;

use fret_data::asset::Visibility;
use fret_syntax::{LineIndex, Parse, SyntaxKind, TextRange};

use crate::source::{ByteSpan, Position, TextEdit, sha256};

pub use assist::{Completion, CompletionKind, Hover, complete, hover, hover_projection};
pub(crate) use assist::{DescriptorSite, DescriptorSiteKind};
pub use index::{deprecation, documentation};
pub use module_scope::{ImportedSymbol, SymbolSite};
pub(crate) use projection::{ProjectedTag, imported_document, resolve_projected_tag};
pub use rename::{Projection, RenameDocument, RenameError, plan_rename, plan_rename_with_catalog};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Span {
    pub bytes: ByteSpan,
    pub start: Position,
    pub end: Position,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Location {
    pub uri: String,
    pub revision: String,
    pub span: Span,
}

impl Location {
    pub(crate) fn new(index: &DocumentIndex, span: Span) -> Self {
        Self {
            uri: index.uri().to_owned(),
            revision: index.revision().to_owned(),
            span,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum SymbolKind {
    ImportAlias,
    SelectiveAlias,
    Template,
    Param,
    State,
    Computed,
    Extern,
    Action,
    Handle,
    Anchor,
    Layer,
    Enum,
    EnumCase,
    Record,
    TypeAlias,
    TypeParameter,
    Context,
    Function,
    Constant,
    Field,
    StyleFact,
    Event,
    Output,
    Theme,
    Token,
    Slot,
    PublicPart,
    PrivatePart,
    SlotBinding,
    Local,
    Keyframes,
    Keymap,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Symbol {
    pub name: String,
    pub kind: SymbolKind,
    pub span: Span,
    pub declaration: Span,
    pub scope: ByteSpan,
    pub exported: bool,
    pub visibility: Visibility,
    pub documentation: Option<String>,
    pub deprecation: Option<Deprecation>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Deprecation {
    pub note: Option<String>,
    pub since: Option<String>,
}

impl Deprecation {
    pub fn markdown(&self) -> String {
        let mut text = String::from("**Deprecated**");
        if let Some(since) = &self.since {
            text.push_str(" since ");
            text.push_str(since);
        }
        if let Some(note) = &self.note {
            text.push_str("\n\n");
            text.push_str(note);
        }
        text
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ReferenceKind {
    ImportAlias,
    ImportItem,
    Node,
    Selector,
    Value,
    Constant,
    Write,
    Call,
    Action,
    Handle,
    Token,
    Type,
    TypeQualifier,
    Context,
    EnumCase,
    Theme,
    Keyframes,
    Param,
    PublicPart,
    PartExport,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reference {
    pub name: String,
    pub qualifier: Option<String>,
    pub kind: ReferenceKind,
    pub span: Span,
    pub(crate) owner: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Import {
    pub path: String,
    pub span: Span,
    pub alias: Option<String>,
    pub scope: ByteSpan,
    pub exported: bool,
    pub visibility: Visibility,
    pub selection: Option<Vec<ImportSelection>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportSelection {
    pub name: String,
    pub span: Span,
    pub alias: Option<Span>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Construct {
    pub kind: SyntaxKind,
    pub span: Span,
    pub name: Option<String>,
    pub name_span: Option<Span>,
}

/// One physical source revision, with CST-derived declarations and references.
#[derive(Clone, Debug)]
pub struct DocumentIndex {
    uri: String,
    revision: String,
    parse: Parse,
    lines: LineIndex,
    imports: Vec<Import>,
    symbols: Vec<Symbol>,
    references: Vec<Reference>,
    constructs: Vec<Construct>,
    slot_bindings: Vec<projection::SlotBinding>,
}

impl DocumentIndex {
    pub fn new(uri: impl Into<String>, source: &str) -> Self {
        Self::from_parse(uri, fret_syntax::parse(source))
    }

    /// Index an existing module parse, including any recovered items.
    pub fn from_parse(uri: impl Into<String>, parse: Parse) -> Self {
        let mut index = Self {
            uri: uri.into(),
            revision: sha256(parse.source().as_bytes()),
            lines: parse.line_index(),
            parse,
            imports: Vec::new(),
            symbols: Vec::new(),
            references: Vec::new(),
            constructs: Vec::new(),
            slot_bindings: Vec::new(),
        };
        index.collect();
        index
    }

    pub fn uri(&self) -> &str {
        &self.uri
    }

    pub fn revision(&self) -> &str {
        &self.revision
    }

    pub fn source(&self) -> &str {
        self.parse.source()
    }

    pub fn parse(&self) -> &Parse {
        &self.parse
    }

    pub fn imports(&self) -> &[Import] {
        &self.imports
    }

    pub fn symbols(&self) -> &[Symbol] {
        &self.symbols
    }

    pub fn references(&self) -> &[Reference] {
        &self.references
    }

    pub fn constructs(&self) -> &[Construct] {
        &self.constructs
    }

    pub fn byte_offset(&self, position: Position) -> Option<usize> {
        let offset = self.lines.utf16_offset(fret_syntax::Position {
            line: position.line.try_into().ok()?,
            column: position.character.try_into().ok()?,
        })?;
        Some(offset as usize)
    }

    pub fn position(&self, offset: usize) -> Option<Position> {
        let position = self.lines.utf16_position(offset.try_into().ok()?)?;
        Some(Position {
            line: position.line as usize,
            character: position.column as usize,
        })
    }

    pub fn span(&self, range: TextRange) -> Option<Span> {
        let bytes = bytes(range);
        Some(Span {
            bytes,
            start: self.position(bytes.start)?,
            end: self.position(bytes.end)?,
        })
    }

    pub fn reparse(
        &self,
        revision: &str,
        edit: &TextEdit,
    ) -> Result<Self, crate::source::EditError> {
        use crate::source::EditError;

        if revision != self.revision() {
            return Err(EditError::Stale);
        }
        let invalid = EditError::InvalidSpan {
            start: edit.start,
            end: edit.end,
        };
        self.source()
            .get(edit.start..edit.end)
            .ok_or(invalid.clone())?;
        let start = u32::try_from(edit.start).map_err(|_| invalid.clone())?;
        let end = u32::try_from(edit.end).map_err(|_| invalid)?;
        let parse = fret_syntax::reparse_incremental(
            &self.parse,
            fret_syntax::TextEdit {
                range: TextRange::new(start, end),
                replacement: edit.replacement.clone(),
            },
        );
        match parse.diagnostics().last().map(|diagnostic| diagnostic.code) {
            Some(fret_syntax::DiagnosticCode::ByteLimitExceeded) => {
                return Err(EditError::ByteLimitExceeded);
            }
            Some(fret_syntax::DiagnosticCode::InvalidEdit) => {
                return Err(EditError::InvalidSpan {
                    start: edit.start,
                    end: edit.end,
                });
            }
            _ => {}
        }
        Ok(Self::from_parse(self.uri.clone(), parse))
    }
}

pub(crate) fn bytes(range: TextRange) -> ByteSpan {
    ByteSpan {
        start: range.start as usize,
        end: range.end as usize,
    }
}

fn covers(span: ByteSpan, offset: usize) -> bool {
    span.start <= offset && offset <= span.end
}

fn hits(span: ByteSpan, offset: usize) -> bool {
    span.start <= offset && offset < span.end
}
