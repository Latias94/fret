//! Source-backed Native indexing, language assistance and rename planning.

mod assist;
pub(crate) mod index;
mod projection;
mod rename;

use fret_syntax::{LineIndex, Parse, SyntaxKind, TextRange};

use crate::source::{ByteSpan, Position, TextEdit, sha256};

pub(crate) use assist::{DescriptorSite, DescriptorSiteKind};
pub use assist::{
    NativeCompletion, NativeCompletionKind, NativeHover, complete_native, hover_native,
    hover_native_projection,
};
pub(crate) use projection::{ProjectedTag, resolve_projected_tag};
pub use rename::{
    NativeProjection, NativeRenameDocument, NativeRenameError, plan_native_rename,
    plan_native_rename_with_catalog,
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NativeSpan {
    pub bytes: ByteSpan,
    pub start: Position,
    pub end: Position,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeLocation {
    pub uri: String,
    pub revision: String,
    pub span: NativeSpan,
}

impl NativeLocation {
    pub(crate) fn new(index: &NativeDocumentIndex, span: NativeSpan) -> Self {
        Self {
            uri: index.uri().to_owned(),
            revision: index.revision().to_owned(),
            span,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum NativeSymbolKind {
    ImportAlias,
    Template,
    Param,
    State,
    Computed,
    Extern,
    Action,
    Handle,
    Anchor,
    Layer,
    Recipe,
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
pub struct NativeSymbol {
    pub name: String,
    pub kind: NativeSymbolKind,
    pub span: NativeSpan,
    pub declaration: NativeSpan,
    pub scope: ByteSpan,
    pub exported: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeReferenceKind {
    ImportAlias,
    Node,
    Selector,
    Value,
    Write,
    Call,
    Action,
    Handle,
    Token,
    Type,
    Param,
    PublicPart,
    PartExport,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeReference {
    pub name: String,
    pub qualifier: Option<String>,
    pub kind: NativeReferenceKind,
    pub span: NativeSpan,
    pub(crate) owner: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeImport {
    pub path: String,
    pub span: NativeSpan,
    pub alias: Option<String>,
    pub scope: ByteSpan,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeConstruct {
    pub kind: SyntaxKind,
    pub span: NativeSpan,
    pub name: Option<String>,
    pub name_span: Option<NativeSpan>,
}

/// One physical source revision, with CST-derived declarations and references.
#[derive(Clone, Debug)]
pub struct NativeDocumentIndex {
    uri: String,
    revision: String,
    parse: Parse,
    lines: LineIndex,
    imports: Vec<NativeImport>,
    symbols: Vec<NativeSymbol>,
    references: Vec<NativeReference>,
    constructs: Vec<NativeConstruct>,
    slot_bindings: Vec<projection::SlotBinding>,
}

impl NativeDocumentIndex {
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

    pub fn imports(&self) -> &[NativeImport] {
        &self.imports
    }

    pub fn symbols(&self) -> &[NativeSymbol] {
        &self.symbols
    }

    pub fn references(&self) -> &[NativeReference] {
        &self.references
    }

    pub fn constructs(&self) -> &[NativeConstruct] {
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

    pub fn span(&self, range: TextRange) -> Option<NativeSpan> {
        let bytes = bytes(range);
        Some(NativeSpan {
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
