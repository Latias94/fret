//! Stable diagnostics over a Native source revision and its descriptor projection.

use fret_data::schema::{DescriptorCatalog, TagDescriptor};
use fret_syntax::DiagnosticCode;

use super::catalog::TagScope;
use super::semantic::{
    DescriptorSite, DescriptorSiteKind, NativeDocumentIndex, NativeLocation, NativeProjection,
    NativeSpan, NativeSymbolKind, ProjectedTag, resolve_projected_tag,
};
use crate::{Severity, Source, TextEdit};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeDiagnosticCode {
    Syntax(DiagnosticCode),
    AmbiguousTag,
    UnknownProperty,
    UnknownPart,
    UnknownPublicPart,
    UnknownEvent,
    UnknownOutput,
    InvalidBinding,
    InvalidDirectiveOwner,
}

impl NativeDiagnosticCode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Syntax(code) => match code {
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
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeQuickFix {
    pub title: String,
    pub revision: String,
    pub edits: Vec<TextEdit>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeDiagnostic {
    pub code: NativeDiagnosticCode,
    pub severity: Severity,
    pub uri: String,
    pub revision: String,
    pub primary: NativeSpan,
    pub related: Vec<NativeLocation>,
    pub message: String,
    pub inferred: bool,
    pub fixes: Vec<NativeQuickFix>,
}

impl NativeDiagnostic {
    fn new(
        index: &NativeDocumentIndex,
        code: NativeDiagnosticCode,
        primary: NativeSpan,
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
            fixes: Vec::new(),
        }
    }
}

/// Return syntax diagnostics on the original revision and descriptor checks on
/// strict syntax. An absent descriptor may represent a template from another
/// document; full import/semantic validation is supplied by compilation.
pub fn native_diagnostics(
    index: &NativeDocumentIndex,
    catalog: &DescriptorCatalog,
    scope: &TagScope,
) -> Vec<NativeDiagnostic> {
    native_projection_diagnostics(
        &NativeProjection {
            index,
            imports: Default::default(),
        },
        &[],
        catalog,
        scope,
    )
}

/// Check a document with its resolved physical import projections.
pub fn native_projection_diagnostics(
    projection: &NativeProjection<'_>,
    documents: &[NativeProjection<'_>],
    catalog: &DescriptorCatalog,
    scope: &TagScope,
) -> Vec<NativeDiagnostic> {
    let index = projection.index;
    let mut diagnostics: Vec<_> = index
        .parse()
        .diagnostics()
        .iter()
        .filter_map(|syntax| {
            let primary = index.span(syntax.range)?;
            let mut diagnostic = NativeDiagnostic::new(
                index,
                NativeDiagnosticCode::Syntax(syntax.code),
                primary,
                syntax.message.clone(),
            );
            diagnostic.inferred = syntax.inferred;
            diagnostic.related = syntax
                .related
                .iter()
                .filter_map(|range| {
                    index
                        .span(*range)
                        .map(|span| NativeLocation::new(index, span))
                })
                .collect();
            Some(diagnostic)
        })
        .collect();
    if !index.parse().is_ok() {
        return diagnostics;
    }
    for template in index
        .symbols()
        .iter()
        .filter(|symbol| symbol.kind == NativeSymbolKind::Template)
    {
        if let Err(error) = resolve_projected_tag(
            projection,
            documents,
            catalog,
            scope,
            &template.name,
            template.span.bytes.start,
        ) {
            let mut diagnostic = NativeDiagnostic::new(
                index,
                NativeDiagnosticCode::AmbiguousTag,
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
                let mut diagnostic = NativeDiagnostic::new(
                    index,
                    NativeDiagnosticCode::AmbiguousTag,
                    primary,
                    error.message,
                );
                diagnostic.related = error.related;
                diagnostics.push(diagnostic);
            }
            Ok(Some(ProjectedTag::Descriptor(tag))) => {
                if let Some((code, candidates)) = unknown_member(tag, &site) {
                    let mut diagnostic = NativeDiagnostic::new(
                        index,
                        code,
                        primary,
                        format!("{} has no {:?} named `{}`", tag.key, site.kind, site.name),
                    );
                    if let Some(fix) = make_fix(index, catalog, scope, &site, candidates) {
                        diagnostic.fixes.push(fix);
                    }
                    diagnostics.push(diagnostic);
                } else if let Some((code, message)) = site_error(tag, &site) {
                    diagnostics.push(NativeDiagnostic::new(index, code, primary, message));
                }
            }
            _ => {}
        }
    }
    diagnostics.sort_by_key(|diagnostic| diagnostic.primary.bytes);
    diagnostics
}

fn unknown_member<'a>(
    tag: &'a TagDescriptor,
    site: &DescriptorSite,
) -> Option<(NativeDiagnosticCode, Vec<&'a str>)> {
    use super::catalog::{canonical_descriptor_property, general_descriptor_properties};
    use DescriptorSiteKind as D;
    use NativeDiagnosticCode as C;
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
            tag.parts.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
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
                .collect(),
        ),
        D::Tag | D::Directive => return None,
    };
    (!members.contains(&site.name.as_str())).then_some((code, members))
}

fn site_error(
    tag: &TagDescriptor,
    site: &DescriptorSite,
) -> Option<(NativeDiagnosticCode, String)> {
    use fret_data::schema::BindingMode;
    if site.kind == DescriptorSiteKind::Property
        && site.binding_write
        && let Some(property) = super::catalog::canonical_descriptor_property(tag, &site.name)
        && !property.modes.contains(&BindingMode::Write)
    {
        return Some((
            NativeDiagnosticCode::InvalidBinding,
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
            NativeDiagnosticCode::InvalidDirectiveOwner,
            format!(
                "@{} does not permit the {owner} owner for {}",
                site.name, tag.key
            ),
        ));
    }
    None
}

fn one_typo(a: &str, b: &str) -> bool {
    let (a, b) = if a.len() <= b.len() {
        (a.as_bytes(), b.as_bytes())
    } else {
        (b.as_bytes(), a.as_bytes())
    };
    if b.len() - a.len() > 1 {
        return false;
    }
    let prefix = a.iter().zip(b).take_while(|(a, b)| a == b).count();
    if a.len() == b.len() {
        prefix < a.len() && a[prefix + 1..] == b[prefix + 1..]
    } else {
        a[prefix..] == b[prefix + 1..]
    }
}

fn make_fix(
    index: &NativeDocumentIndex,
    catalog: &DescriptorCatalog,
    scope: &TagScope,
    site: &DescriptorSite,
    mut candidates: Vec<&str>,
) -> Option<NativeQuickFix> {
    candidates.sort_unstable();
    candidates.dedup();
    let mut candidates = candidates
        .into_iter()
        .filter(|candidate| one_typo(&site.name, candidate));
    let replacement = candidates.next()?;
    if candidates.next().is_some() {
        return None;
    }
    let edit = TextEdit {
        start: site.range.start as usize,
        end: site.range.end as usize,
        replacement: replacement.to_owned(),
    };
    let source = Source::new(index.uri(), index.source());
    let candidate = source
        .apply(index.revision(), std::slice::from_ref(&edit))
        .ok()?;
    let candidate = NativeDocumentIndex::new(index.uri(), candidate.text());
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
                && canonical_descriptor_property(tag, &other.name)
                    .is_some_and(|property| property.key == target.key)
        }) {
            return None;
        }
    }
    Some(NativeQuickFix {
        title: format!("Replace with `{replacement}`"),
        revision: index.revision().to_owned(),
        edits: vec![edit],
    })
}
