//! Stable diagnostics over a Fret source revision and its descriptor projection.

pub use crate::compiler_diagnostics::{
    Applicability, BlueprintChecks, Diagnostic, DiagnosticTag, RelatedSpan, Severity, apply_fixes,
    check_blueprint, check_error,
};

use fret_data::schema::{DescriptorCatalog, TagDescriptor};
use fret_syntax::{DiagnosticCode, TextRange};

use super::catalog::TagScope;
use super::semantic::{
    DescriptorSite, DescriptorSiteKind, DocumentIndex, Location, ProjectedTag, Projection, Span,
    SymbolKind, resolve_projected_tag,
};
use crate::{Source, TextEdit};

mod authoring;
mod quotes;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SourceDiagnosticCode {
    Syntax(DiagnosticCode),
    AmbiguousTag,
    UnknownProperty,
    UnknownPart,
    UnknownPublicPart,
    UnknownEvent,
    UnknownOutput,
    InvalidBinding,
    InvalidDirectiveOwner,
    InvalidClipPolygon,
    MissingInoutForwarding,
    UnknownEnumCase,
    NonStandardAcronym,
    UnusedBinding,
    NonSnakeModuleFilename,
    RustKeywordCollision,
}

impl SourceDiagnosticCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Syntax(code) => match code {
                DiagnosticCode::InvalidHeader => "syntax.invalid-header",
                DiagnosticCode::RepeatedHeader => "syntax.repeated-header",
                DiagnosticCode::UnsupportedGrammarRevision => "syntax.unsupported-grammar-revision",
                DiagnosticCode::InvalidUtf8 => "syntax.invalid-utf8",
                DiagnosticCode::ZeroWidthControlCharacter => "syntax.zero-width-control-character",
                DiagnosticCode::ControlCharacter => "syntax.control-character",
                DiagnosticCode::DuplicateModifier => "syntax.duplicate-modifier",
                DiagnosticCode::MissingHeader => "syntax.missing-header",
                DiagnosticCode::InvalidNumberSuffix => "syntax.invalid-number-suffix",
                DiagnosticCode::InvalidColor => "syntax.invalid-color",
                DiagnosticCode::UnterminatedString => "syntax.unterminated-string",
                DiagnosticCode::UnterminatedComment => "syntax.unterminated-comment",
                DiagnosticCode::InvalidEscape => "syntax.invalid-escape",
                DiagnosticCode::UnexpectedToken => "syntax.unexpected-token",
                DiagnosticCode::MissingExpression => "syntax.missing-expression",
                DiagnosticCode::MissingColon => "syntax.missing-colon",
                DiagnosticCode::ChainedComparison => "syntax.chained-comparison",
                DiagnosticCode::InvalidSelector => "syntax.invalid-selector",
                DiagnosticCode::DepthLimitExceeded => "syntax.depth-limit-exceeded",
                DiagnosticCode::BareCarriageReturn => "syntax.bare-carriage-return",
                DiagnosticCode::BidiControlCharacter => "syntax.bidi-control-character",
                DiagnosticCode::ByteLimitExceeded => "syntax.byte-limit-exceeded",
                DiagnosticCode::TokenLimitExceeded => "syntax.token-limit-exceeded",
                DiagnosticCode::ErrorLimitExceeded => "syntax.error-limit-exceeded",
                DiagnosticCode::InvalidDirective => "syntax.invalid-directive",
                DiagnosticCode::InvalidIdentifier => "syntax.invalid-identifier",
                DiagnosticCode::InvalidPrecision => "syntax.invalid-precision",
                DiagnosticCode::InvalidEdit => "syntax.invalid-edit",
                _ => "syntax.other",
            },
            Self::AmbiguousTag => "descriptor.ambiguous-tag",
            Self::UnknownProperty => "descriptor.unknown-property",
            Self::UnknownPart => "descriptor.unknown-part",
            Self::UnknownPublicPart => "descriptor.unknown-public-part",
            Self::UnknownEvent => "descriptor.unknown-event",
            Self::UnknownOutput => "descriptor.unknown-output",
            Self::InvalidBinding => "descriptor.invalid-binding",
            Self::InvalidDirectiveOwner => "descriptor.invalid-directive-owner",
            Self::InvalidClipPolygon => "authoring.invalid-clip-polygon",
            Self::MissingInoutForwarding => "authoring.missing-inout-forwarding",
            Self::UnknownEnumCase => "authoring.unknown-enum-case",
            Self::NonStandardAcronym => "non_standard_acronym",
            Self::UnusedBinding => "unused_binding",
            Self::NonSnakeModuleFilename => "non_snake_module_filename",
            Self::RustKeywordCollision => "rust_keyword_collision",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct QuickFix {
    pub title: String,
    pub revision: String,
    pub edits: Vec<TextEdit>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceDiagnostic {
    pub code: SourceDiagnosticCode,
    pub severity: Severity,
    pub uri: String,
    pub revision: String,
    pub primary: Span,
    pub related: Vec<Location>,
    pub message: String,
    pub inferred: bool,
    /// Guidance to display when there is no automatic edit.
    pub help: Option<String>,
    pub fixes: Vec<QuickFix>,
}

impl SourceDiagnostic {
    pub fn into_diagnostic(self) -> Diagnostic {
        let mut result = Diagnostic::unresolved(&self.uri, self.message);
        result.code = self.code.as_str();
        result.severity = self.severity;
        result.span = self.primary.bytes;
        result.line = self.primary.start.line + 1;
        result.column = self.primary.start.character + 1;
        result.related_spans = self
            .related
            .into_iter()
            .map(|location| RelatedSpan {
                uri: location.uri,
                span: location.span.bytes,
                message: "Related source".into(),
            })
            .collect();
        if let Some(fix) = self
            .fixes
            .into_iter()
            .find(|fix| fix.revision == self.revision)
        {
            result.fix = Some(fix.title);
            result.edits = fix.edits;
            result.applicability = Some(Applicability::MachineApplicable);
        } else if let Some(help) = self.help {
            result.set_help(help);
        }
        result.version = Some(self.revision);
        result
    }

    fn suggest_edit(&mut self, title: impl Into<String>, edit: TextEdit) {
        self.fixes.push(QuickFix {
            title: title.into(),
            revision: self.revision.clone(),
            edits: vec![edit],
        });
    }

    fn new(
        index: &DocumentIndex,
        code: SourceDiagnosticCode,
        primary: Span,
        message: String,
    ) -> Self {
        Self {
            code,
            severity: Severity::Error,
            uri: index.uri().to_owned(),
            revision: index.revision().to_owned(),
            primary,
            related: Vec::new(),
            message,
            inferred: false,
            help: None,
            fixes: Vec::new(),
        }
    }

    pub(crate) fn warning(
        index: &DocumentIndex,
        code: SourceDiagnosticCode,
        range: TextRange,
        message: String,
    ) -> Option<Self> {
        let mut diagnostic = Self::new(index, code, index.span(range)?, message);
        diagnostic.severity = Severity::Warning;
        Some(diagnostic)
    }
}

/// Keep source diagnostics at precise editor sites and omit compiler reports at the same site.
pub fn distinct_compiler_diagnostics<'a>(
    source: impl IntoIterator<Item = &'a Diagnostic>,
    mut compiler: Vec<Diagnostic>,
) -> Vec<Diagnostic> {
    let key = |severity, code| {
        if severity == Severity::Error {
            ""
        } else {
            code
        }
    };
    let sites: std::collections::BTreeSet<_> = source
        .into_iter()
        .map(|item| {
            (
                item.uri.as_str(),
                item.span,
                item.severity,
                key(item.severity, item.code),
            )
        })
        .collect();
    compiler.retain(|item| {
        !sites.contains(&(
            item.uri.as_str(),
            item.span,
            item.severity,
            key(item.severity, item.code),
        ))
    });
    compiler
}

/// Check the filename, syntax, descriptor sites and naming conventions in one document.
/// Use [`projection_diagnostics`] when resolved import sources are available.
pub fn source_diagnostics(
    index: &DocumentIndex,
    catalog: &DescriptorCatalog,
    scope: &TagScope,
) -> Vec<SourceDiagnostic> {
    projection_diagnostics(
        &Projection {
            index,
            imports: Default::default(),
        },
        &[],
        catalog,
        scope,
    )
}

/// Check a document and run source lints with its resolved physical import projections.
pub fn projection_diagnostics(
    projection: &Projection<'_>,
    documents: &[Projection<'_>],
    catalog: &DescriptorCatalog,
    scope: &TagScope,
) -> Vec<SourceDiagnostic> {
    let index = projection.index;
    let mut diagnostics: Vec<_> = crate::lint::filename_warning(index).into_iter().collect();
    diagnostics.extend(index.parse().diagnostics().iter().filter_map(|syntax| {
        let primary = index.span(syntax.range)?;
        let mut diagnostic = SourceDiagnostic::new(
            index,
            SourceDiagnosticCode::Syntax(syntax.code),
            primary,
            syntax.message.clone(),
        );
        diagnostic.inferred = syntax.inferred;
        diagnostic.related = syntax
            .related
            .iter()
            .filter_map(|range| index.span(*range).map(|span| Location::new(index, span)))
            .collect();
        if let Some(fix) = syntax_quick_fix(index, syntax) {
            diagnostic.fixes.push(fix);
        } else if index.parse().revision() == Some("1") {
            quotes::suggest(index, syntax, &mut diagnostic);
        }
        Some(diagnostic)
    }));
    if !index.parse().is_ok() {
        return diagnostics;
    }
    diagnostics.extend(crate::lint::naming_lints(projection, documents));
    for template in index
        .symbols()
        .iter()
        .filter(|symbol| symbol.kind == SymbolKind::Template)
    {
        if let Err(error) = resolve_projected_tag(
            projection,
            documents,
            catalog,
            scope,
            &template.name,
            template.span.bytes.start,
        ) {
            let mut diagnostic = SourceDiagnostic::new(
                index,
                SourceDiagnosticCode::AmbiguousTag,
                template.span,
                error.message,
            );
            diagnostic.related = error
                .related
                .into_iter()
                .filter(|location| location.uri != index.uri() || location.span != template.span)
                .collect();
            diagnostics.push(diagnostic);
        }
    }
    for site in index.descriptor_sites(catalog, scope) {
        let Some(primary) = index.span(site.range) else {
            continue;
        };
        match resolve_projected_tag(
            projection,
            documents,
            catalog,
            scope,
            &site.owner,
            primary.bytes.start,
        ) {
            Err(error) if site.kind == DescriptorSiteKind::Tag => {
                let mut diagnostic = SourceDiagnostic::new(
                    index,
                    SourceDiagnosticCode::AmbiguousTag,
                    primary,
                    error.message,
                );
                diagnostic.related = error.related;
                diagnostics.push(diagnostic);
            }
            Ok(Some(ProjectedTag::Descriptor(tag))) => {
                if let Some((code, candidates)) = unknown_member(tag, &site) {
                    let mut diagnostic = SourceDiagnostic::new(
                        index,
                        code,
                        primary,
                        format!("{} has no {:?} named `{}`", tag.key, site.kind, site.name),
                    );
                    if let Some(fix) = make_fix(index, catalog, scope, &site, candidates) {
                        diagnostic.fixes.push(fix);
                    } else if site.kind == DescriptorSiteKind::Property {
                        diagnostic.help = Some(format!(
                            "Run `fret docs {}` for the accepted properties. Check for an existing assignment before renaming.",
                            tag.key
                        ));
                    }
                    diagnostics.push(diagnostic);
                } else if let Some((code, message)) = site_error(tag, &site) {
                    diagnostics.push(SourceDiagnostic::new(index, code, primary, message));
                }
            }
            _ => {}
        }
    }
    authoring::check(projection, documents, catalog, scope, &mut diagnostics);
    diagnostics.sort_by_key(|diagnostic| diagnostic.primary.bytes);
    diagnostics
}

fn syntax_quick_fix(index: &DocumentIndex, syntax: &fret_syntax::Diagnostic) -> Option<QuickFix> {
    use fret_syntax::SyntaxKind as K;

    let range = syntax.range;
    let text = index.parse().source();
    let start = range.start as usize;
    let end = range.end as usize;
    let subject = text.get(start..end)?;
    let (title, edits) = if syntax.message.starts_with("event names use snake_case") {
        let replacement = subject.replace('-', "_");
        if replacement == subject {
            return None;
        }
        (
            format!("Use `{replacement}`"),
            vec![TextEdit {
                start,
                end,
                replacement,
            }],
        )
    } else if syntax
        .message
        .starts_with("node handle `&name` must appear before")
        && subject.len() > 1
    {
        let node = index.parse().root().descendants().find(|node| {
            node.kind() == K::Node
                && node
                    .children()
                    .any(|child| child.kind() == K::ErrorNode && child.range() == range)
        })?;
        let actuals = node
            .children()
            .find(|child| child.kind() == K::Actuals)?
            .range();
        let insertion = actuals.start as usize;
        let after_actuals = actuals.end as usize;
        let remove = if text
            .get(after_actuals..start)?
            .bytes()
            .all(|byte| matches!(byte, b' ' | b'\t'))
        {
            after_actuals
        } else {
            start
        };
        let space = if text
            .as_bytes()
            .get(insertion.checked_sub(1)?)
            .is_some_and(u8::is_ascii_whitespace)
        {
            ""
        } else {
            " "
        };
        (
            "Move the node handle before the arguments".into(),
            vec![
                TextEdit {
                    start: insertion,
                    end: insertion,
                    replacement: format!("{space}{subject}"),
                },
                TextEdit {
                    start: remove,
                    end,
                    replacement: String::new(),
                },
            ],
        )
    } else {
        return None;
    };
    Some(QuickFix {
        title,
        revision: index.revision().to_owned(),
        edits,
    })
}

fn unknown_member<'a>(
    tag: &'a TagDescriptor,
    site: &DescriptorSite,
) -> Option<(SourceDiagnosticCode, Vec<&'a str>)> {
    use super::catalog::{canonical_descriptor_property, general_descriptor_properties};
    use DescriptorSiteKind as D;
    use SourceDiagnosticCode as C;
    if site.name.is_empty() {
        return None;
    }
    // Unknown directives are legal opaque additions at the syntax boundary.
    if matches!(site.kind, D::Tag | D::Directive) {
        return None;
    }
    let (code, members) = match site.kind {
        D::Property => {
            if canonical_descriptor_property(tag, &site.name).is_some() {
                return None;
            }
            (
                C::UnknownProperty,
                tag.properties
                    .iter()
                    .chain(general_descriptor_properties())
                    .map(|p| p.key.as_str())
                    .collect(),
            )
        }
        D::Part => (
            C::UnknownPart,
            tag.parts
                .iter()
                .filter(|p| !super::parts::is_implicit_root_part(p))
                .map(|p| p.id.as_str())
                .collect::<Vec<_>>(),
        ),
        D::PublicPart => (
            C::UnknownPublicPart,
            tag.public_parts.iter().map(|p| p.key.as_str()).collect(),
        ),
        D::Event => (
            C::UnknownEvent,
            tag.events.iter().map(|e| e.key.as_str()).collect(),
        ),
        D::Output => (
            C::UnknownOutput,
            tag.outputs
                .iter()
                .filter(|o| o.visibility == fret_data::schema::OutputVisibility::Public)
                .map(|o| o.key.as_str())
                .chain(fret_data::schema::VISUAL_PROJECTION_STATES.map(|(name, _)| name))
                .collect(),
        ),
        D::Tag | D::Directive => return None,
    };
    (!members.contains(&site.name.as_str())).then_some((code, members))
}

fn site_error(
    tag: &TagDescriptor,
    site: &DescriptorSite,
) -> Option<(SourceDiagnosticCode, String)> {
    use fret_data::schema::BindingMode;
    if site.kind == DescriptorSiteKind::Property
        && site.binding_write
        && let Some(property) = super::catalog::canonical_descriptor_property(tag, &site.name)
        && !property.modes.contains(&BindingMode::Write)
    {
        return Some((
            SourceDiagnosticCode::InvalidBinding,
            format!("{} does not permit a writable binding", site.name),
        ));
    }
    if site.kind == DescriptorSiteKind::Directive
        && let Some(directive) = tag
            .directives
            .iter()
            .find(|directive| directive.key == site.name)
        && let Some(owner) = site.directive_owner
        && !directive.owners.contains(owner)
    {
        return Some((
            SourceDiagnosticCode::InvalidDirectiveOwner,
            format!(
                "@{} does not permit the {owner} owner for {}",
                site.name, tag.key
            ),
        ));
    }
    None
}

fn one_typo(left: &str, right: &str) -> bool {
    let (short, long) = if left.len() <= right.len() {
        (left.as_bytes(), right.as_bytes())
    } else {
        (right.as_bytes(), left.as_bytes())
    };
    if long.len() - short.len() > 1 {
        return false;
    }
    let prefix = short
        .iter()
        .zip(long)
        .take_while(|(left, right)| left == right)
        .count();
    if short.len() == long.len() {
        prefix < short.len()
            && (short[prefix + 1..] == long[prefix + 1..]
                || prefix + 1 < short.len()
                    && short[prefix] == long[prefix + 1]
                    && short[prefix + 1] == long[prefix]
                    && short[prefix + 2..] == long[prefix + 2..])
    } else {
        short[prefix..] == long[prefix + 1..]
    }
}

pub(crate) fn unique_typo<'a>(
    word: &str,
    candidates: impl IntoIterator<Item = &'a str>,
) -> Option<&'a str> {
    let candidates: std::collections::BTreeSet<_> = candidates.into_iter().collect();
    if candidates.contains(word) {
        return None;
    }
    let mut folded = candidates
        .iter()
        .copied()
        .filter(|candidate| word.eq_ignore_ascii_case(candidate));
    if let Some(candidate) = folded.next() {
        return folded.next().is_none().then_some(candidate);
    }
    let mut typos = candidates
        .iter()
        .copied()
        .filter(|candidate| one_typo(word, candidate));
    let candidate = typos.next()?;
    typos.next().is_none().then_some(candidate)
}

fn make_fix(
    index: &DocumentIndex,
    catalog: &DescriptorCatalog,
    scope: &TagScope,
    site: &DescriptorSite,
    candidates: Vec<&str>,
) -> Option<QuickFix> {
    let replacement = unique_typo(&site.name, candidates.iter().copied())?;
    let edit = TextEdit {
        start: site.range.start as usize,
        end: site.range.end as usize,
        replacement: replacement.to_owned(),
    };
    let source = Source::new(index.uri(), index.source());
    let candidate = source
        .apply(index.revision(), std::slice::from_ref(&edit))
        .ok()?;
    let candidate = DocumentIndex::new(index.uri(), candidate.text());
    if !candidate.parse().is_ok() {
        return None;
    }
    let sites = candidate.descriptor_sites(catalog, scope);
    let corrected = sites.iter().find(|other| {
        other.range.start == site.range.start
            && other.kind == site.kind
            && other.owner == site.owner
            && other.name == replacement
    })?;
    let tag = scope.resolve(catalog, &corrected.owner).ok()??;
    if unknown_member(tag, corrected).is_some() || site_error(tag, corrected).is_some() {
        return None;
    }
    if corrected.kind == DescriptorSiteKind::Part {
        use fret_syntax::SyntaxKind as K;
        let root = candidate.parse().root();
        let node = root.descendants().find(|node| {
            node.kind() == K::Node
                && Some(super::semantic::bytes(node.range())) == corrected.container
        })?;
        let (control, tag) = super::parts::part_control(&node, catalog, scope)?;
        super::parts::validate_control_parts(&control, tag, catalog, scope).ok()?;
    }
    if corrected.kind == DescriptorSiteKind::Property {
        use super::catalog::canonical_descriptor_property;
        let target = canonical_descriptor_property(tag, &corrected.name)?;
        if sites.iter().any(|other| {
            other.range != corrected.range
                && other.kind == corrected.kind
                && other.owner == corrected.owner
                && other.container == corrected.container
                && canonical_descriptor_property(tag, &other.name).map_or_else(
                    || unique_typo(&other.name, candidates.iter().copied()) == Some(replacement),
                    |property| property.key == target.key,
                )
        }) {
            return None;
        }
    }
    Some(QuickFix {
        title: format!("Replace with `{replacement}`"),
        revision: index.revision().to_owned(),
        edits: vec![edit],
    })
}
