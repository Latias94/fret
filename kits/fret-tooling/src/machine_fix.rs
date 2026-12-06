//! Revision-pinned diagnostics and candidate edits for common authoring mistakes.

mod bindings;
mod imports;
mod visual;
mod web;

use std::collections::BTreeMap;

use fret_data::schema::DescriptorCatalog;
use fret_syntax::{SyntaxElement, SyntaxKind as K, SyntaxNode, SyntaxToken, TextRange};
use serde::Serialize;

use crate::{
    Applicability, ByteSpan, Diagnostic, DocumentIndex, Severity, Source, TextEdit,
    catalog::TagScope,
    semantic::{ProjectedTag, Projection, Symbol, SymbolKind, bytes, resolve_projected_tag},
};

pub const MACHINE_FIX_SCHEMA_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FixConfidence {
    High,
    NeedsReview,
}

/// All edits in one record belong to its URI and exact SHA-256 source version.
/// Apply the edits of a record atomically. A diagnostic without edits is advisory.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct MachineFixDiagnostic {
    pub code: &'static str,
    pub severity: Severity,
    pub uri: String,
    pub version: String,
    pub span: ByteSpan,
    pub message: String,
    pub fix: String,
    pub confidence: FixConfidence,
    pub edits: Vec<TextEdit>,
    #[serde(skip)]
    line: usize,
    #[serde(skip)]
    column: usize,
}

impl MachineFixDiagnostic {
    pub fn into_diagnostic(self) -> Diagnostic {
        let mut diagnostic = Diagnostic::unresolved(&self.uri, self.message);
        diagnostic.code = self.code;
        diagnostic.severity = self.severity;
        diagnostic.version = Some(self.version);
        diagnostic.span = self.span;
        diagnostic.fix = Some(self.fix);
        diagnostic.applicability = (!self.edits.is_empty()).then_some(match self.confidence {
            FixConfidence::High => Applicability::MachineApplicable,
            FixConfidence::NeedsReview => Applicability::MaybeIncorrect,
        });
        diagnostic.edits = self.edits;
        diagnostic.line = self.line;
        diagnostic.column = self.column;
        diagnostic
    }
}

/// Finds suggestions for the physical source in `projection`. `validate` must
/// check the edited source using the same imports, registrations and policy as
/// the original project. It must not recursively invoke this workflow. An edit
/// that cannot be parsed and validated against that project is not returned.
pub fn machine_fix_diagnostics(
    projection: &Projection<'_>,
    documents: &[Projection<'_>],
    catalog: &DescriptorCatalog,
    scope: &TagScope,
    mut validate: impl FnMut(&Source) -> bool,
) -> Vec<MachineFixDiagnostic> {
    let index = projection.index;
    if index.parse().revision() != Some("1") {
        return Vec::new();
    }
    let analysis = Analysis::new(projection, documents, catalog, scope);
    let root = index.parse().root();
    let mut proposals = Vec::new();
    web::proposals(&analysis, &root, &mut proposals);
    if index.parse().is_ok() {
        bindings::proposals(&analysis, &root, &mut proposals);
        visual::proposals(&analysis, &root, &mut proposals);
    }
    proposals.sort_by_key(|proposal| (proposal.span, proposal.code));
    let mut source = None;
    proposals
        .into_iter()
        .map(|mut proposal| {
            proposal
                .edits
                .sort_unstable_by_key(|edit| (edit.start, edit.end));
            if !proposal.edits.is_empty() {
                let source = source.get_or_insert_with(|| Source::new(index.uri(), index.source()));
                let accepted =
                    source
                        .apply(index.revision(), &proposal.edits)
                        .is_ok_and(|candidate| {
                            fret_syntax::parse(candidate.text()).is_ok() && validate(&candidate)
                        });
                if !accepted {
                    proposal.edits.clear();
                    proposal.confidence = FixConfidence::NeedsReview;
                }
            }
            let position = index.position(proposal.span.start);
            let line = position.map_or(1, |position| position.line + 1);
            let column = position
                .and_then(|position| {
                    index.byte_offset(crate::Position {
                        line: position.line,
                        character: 0,
                    })
                })
                .and_then(|start| index.source().get(start..proposal.span.start))
                .map_or(1, |prefix| prefix.chars().count() + 1);
            MachineFixDiagnostic {
                code: proposal.code,
                severity: proposal.severity,
                uri: index.uri().into(),
                version: index.revision().into(),
                span: proposal.span,
                message: proposal.message,
                fix: proposal.fix,
                confidence: proposal.confidence,
                edits: proposal.edits,
                line,
                column,
            }
        })
        .collect()
}

struct Analysis<'a> {
    projection: &'a Projection<'a>,
    documents: &'a [Projection<'a>],
    catalog: &'a DescriptorCatalog,
    scope: &'a TagScope,
    template_imports: imports::TemplateImports<'a>,
    values: BTreeMap<&'a str, Vec<&'a Symbol>>,
}

impl<'a> Analysis<'a> {
    fn new(
        projection: &'a Projection<'a>,
        documents: &'a [Projection<'a>],
        catalog: &'a DescriptorCatalog,
        scope: &'a TagScope,
    ) -> Self {
        let mut values = BTreeMap::<_, Vec<_>>::new();
        for symbol in projection.index.symbols() {
            if matches!(
                symbol.kind,
                SymbolKind::State
                    | SymbolKind::Param
                    | SymbolKind::Computed
                    | SymbolKind::Extern
                    | SymbolKind::Local
                    | SymbolKind::SlotBinding
            ) {
                values.entry(symbol.name.as_str()).or_default().push(symbol);
            }
        }
        Self {
            projection,
            documents,
            catalog,
            scope,
            template_imports: imports::TemplateImports::new(projection, documents),
            values,
        }
    }

    fn index(&self) -> &'a DocumentIndex {
        self.projection.index
    }

    fn tag(&self, name: &str, offset: usize) -> Option<Option<ProjectedTag<'a>>> {
        self.tag_in(self.projection, self.scope, name, offset)
    }

    fn tag_in(
        &self,
        projection: &Projection<'a>,
        scope: &TagScope,
        name: &str,
        offset: usize,
    ) -> Option<Option<ProjectedTag<'a>>> {
        let tag = resolve_projected_tag(
            projection,
            self.documents,
            self.catalog,
            scope,
            name,
            offset,
        )
        .ok()?;
        if tag.is_some() {
            Some(tag)
        } else {
            self.template_imports.resolve(projection, name, offset)
        }
    }

    fn value(&self, name: &str, offset: usize) -> Option<&'a Symbol> {
        let mut matches = self
            .values
            .get(name)?
            .iter()
            .copied()
            .filter(|symbol| symbol.scope.start <= offset && offset < symbol.scope.end);
        let mut best = matches.next()?;
        let mut ambiguous = false;
        for symbol in matches {
            let width = |symbol: &Symbol| symbol.scope.end - symbol.scope.start;
            match width(symbol).cmp(&width(best)) {
                std::cmp::Ordering::Less => {
                    best = symbol;
                    ambiguous = false;
                }
                std::cmp::Ordering::Equal => ambiguous = true,
                std::cmp::Ordering::Greater => {}
            }
        }
        (!ambiguous).then_some(best)
    }
}

struct Proposal {
    code: &'static str,
    severity: Severity,
    span: ByteSpan,
    message: String,
    fix: String,
    confidence: FixConfidence,
    edits: Vec<TextEdit>,
}

impl Proposal {
    fn new(
        code: &'static str,
        severity: Severity,
        span: TextRange,
        message: impl Into<String>,
        fix: impl Into<String>,
    ) -> Self {
        Self {
            code,
            severity,
            span: bytes(span),
            message: message.into(),
            fix: fix.into(),
            confidence: FixConfidence::NeedsReview,
            edits: Vec::new(),
        }
    }

    fn with_edits(mut self, confidence: FixConfidence, edits: Vec<TextEdit>) -> Self {
        self.confidence = confidence;
        self.edits = edits;
        self
    }
}

fn tokens(node: &SyntaxNode) -> impl Iterator<Item = SyntaxToken> + '_ {
    node.children_with_tokens()
        .filter_map(|element| match element {
            SyntaxElement::Token(token)
                if !token.kind().is_trivia() && token.kind() != K::Missing =>
            {
                Some(token)
            }
            _ => None,
        })
}

fn edit(range: TextRange, replacement: impl Into<String>) -> TextEdit {
    TextEdit {
        start: range.start as usize,
        end: range.end as usize,
        replacement: replacement.into(),
    }
}

fn under<'a>(node: &'a SyntaxNode, kinds: &[K]) -> Option<&'a SyntaxNode> {
    std::iter::successors(node.parent(), |parent| parent.parent())
        .find(|parent| kinds.contains(&parent.kind()))
}

fn comments(node: &SyntaxNode, range: TextRange) -> bool {
    node.descendants().any(|node| {
        node.children_with_tokens().any(|element| {
            matches!(
                element.kind(),
                K::LineComment | K::DocComment | K::BlockComment
            ) && element.range().start < range.end
                && range.start < element.range().end
        })
    })
}
