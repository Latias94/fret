use fret_syntax::{SyntaxKind as K, SyntaxNode, SyntaxToken};

use crate::{
    machine_fix::bindings,
    semantic::{
        Reference, ReferenceKind, SymbolSite, bytes, imported_document,
        index::{child, direct_tokens as tokens, name},
    },
};

use super::*;

pub(super) fn check(
    projection: &Projection<'_>,
    documents: &[Projection<'_>],
    catalog: &DescriptorCatalog,
    scope: &TagScope,
    diagnostics: &mut Vec<SourceDiagnostic>,
) {
    let index = projection.index;
    let resolve =
        |from: &DocumentIndex, path: &str| imported_document(projection, documents, from, path);
    let root = index.parse().root();
    for node in root.descendants() {
        if matches!(
            node.kind(),
            K::Param | K::State | K::Computed | K::ConstDecl | K::Let
        ) && let Some(expression) = node
            .children()
            .find(|expression| matches!(expression.kind(), K::DotEnum | K::NameExpr))
            && let Some(enum_site) = declared_enum(index, &node, resolve)
            && let Some(diagnostic) = enum_case(index, enum_site, &expression, resolve)
        {
            diagnostics.push(diagnostic);
        }
        if node.kind() != K::Node {
            continue;
        }
        let Some(owner) = name(&node) else { continue };
        let mut resolved = None;
        for site in bindings::bindings(&node) {
            let Some((key, _)) = bindings::binding_key(&site) else {
                continue;
            };
            let Some((operator, expression)) = bindings::read_binding(&site) else {
                continue;
            };
            if !matches!(expression.kind(), K::DotEnum | K::NameExpr) {
                continue;
            }
            let Some(tag) = *resolved.get_or_insert_with(|| {
                resolve_projected_tag(
                    projection,
                    documents,
                    catalog,
                    scope,
                    &owner,
                    node.range().start as usize,
                )
                .ok()
                .flatten()
            }) else {
                continue;
            };
            let param = match tag {
                ProjectedTag::Template { index, symbol } if site.kind() == K::Actual => {
                    SymbolSite { index, id: symbol }
                        .syntax()
                        .and_then(|component| {
                            child(&component, K::CompParams)?.children().find(|param| {
                                param.kind() == K::Param
                                    && parameter_name(param)
                                        .is_some_and(|token| token.text() == key)
                            })
                        })
                        .map(|param| (index, param))
                }
                _ => None,
            };
            if let Some(value) = bindings::bare_value(&expression) {
                let reference = reference_at(index, value.range(), ReferenceKind::Value);
                let target = reference
                    .and_then(|reference| index.resolve_reference(reference, resolve).ok());
                if let Some(Some((source, _))) = target {
                    if let Some(diagnostic) = forwarding(
                        index,
                        &site,
                        tag,
                        param.as_ref().map(|(_, param)| param),
                        source,
                        &operator,
                        &value,
                    ) {
                        diagnostics.push(diagnostic);
                    }
                    continue;
                }
                if target.is_none() || bindings::has_pattern_shadow(&site, value.text()) {
                    continue;
                }
            }
            if let Some((param_index, param)) = param
                && let Some(enum_site) = declared_enum(param_index, &param, resolve)
                && let Some(diagnostic) = enum_case(index, enum_site, &expression, resolve)
            {
                diagnostics.push(diagnostic);
            }
        }
    }
}

fn declared_enum<'a>(
    index: &'a DocumentIndex,
    declaration: &SyntaxNode,
    resolve: impl Fn(&DocumentIndex, &str) -> Option<&'a DocumentIndex>,
) -> Option<SymbolSite<'a>> {
    let ty = child(&child(declaration, K::TypeExpr)?, K::Name)?;
    let token = tokens(&ty)
        .filter(|token| token.kind() == K::Ident)
        .last()?;
    let reference = reference_at(index, token.range(), ReferenceKind::Type)?;
    let (site, _) = index.resolve_reference(reference, resolve).ok()??;
    (site.symbol().kind == SymbolKind::Enum).then_some(site)
}

fn issue(
    index: &DocumentIndex,
    code: SourceDiagnosticCode,
    range: TextRange,
    message: String,
) -> Option<SourceDiagnostic> {
    Some(SourceDiagnostic::new(
        index,
        code,
        index.span(range)?,
        message,
    ))
}

fn enum_case<'a>(
    index: &'a DocumentIndex,
    enum_site: SymbolSite<'_>,
    expression: &SyntaxNode,
    resolve: impl Fn(&DocumentIndex, &str) -> Option<&'a DocumentIndex>,
) -> Option<SourceDiagnostic> {
    let (spelling, range, qualified) = match expression.kind() {
        K::NameExpr => {
            let name = child(expression, K::Name)?;
            let identifiers: Vec<_> = tokens(&name)
                .filter(|token| token.kind() == K::Ident)
                .collect();
            let token = identifiers.last()?;
            let qualified = if let [.., qualifier, _] = identifiers.as_slice() {
                let reference =
                    reference_at(index, qualifier.range(), ReferenceKind::TypeQualifier)?;
                let (owner, _) = index.resolve_reference(reference, &resolve).ok()??;
                if owner.index.uri() != enum_site.index.uri() || owner.id != enum_site.id {
                    return None;
                }
                true
            } else {
                let reference = reference_at(index, token.range(), ReferenceKind::Value)?;
                if !matches!(index.resolve_reference(reference, &resolve), Ok(None))
                    || bindings::has_pattern_shadow(expression, token.text())
                {
                    return None;
                }
                false
            };
            (token.text().to_owned(), token.range(), qualified)
        }
        K::DotEnum => {
            let token = tokens(expression).find(|token| token.kind() == K::Ident)?;
            (token.text().to_owned(), token.range(), true)
        }
        _ => return None,
    };
    let declaration = enum_site.syntax()?;
    if child(&declaration, K::TypeParams).is_some() {
        return None;
    }
    let cases: Vec<_> = declaration
        .children()
        .filter(|case| case.kind() == K::EnumCase)
        .filter_map(|case| Some((name(&case)?, child(&case, K::PayloadDecl).is_none())))
        .collect();
    if cases.iter().any(|(case, _)| *case == spelling) {
        return None;
    }
    let enum_name = &enum_site.symbol().name;
    let mut diagnostic = issue(
        index,
        SourceDiagnosticCode::UnknownEnumCase,
        range,
        format!("`{enum_name}` has no case named `{spelling}`"),
    )?;
    if let Some(case) = unique_typo(&spelling, cases.iter().map(|(case, _)| case.as_str()))
        && cases.iter().any(|(name, unit)| name == case && *unit)
        && (qualified || !shadows_case(index, expression, case, range, resolve))
    {
        diagnostic.suggest_edit(format!("Use `{case}`"), edit(range, case.to_owned()));
    } else {
        diagnostic.help = Some(format!(
            "Use a declared case of `{enum_name}` with its payload, if any"
        ));
    }
    Some(diagnostic)
}

fn shadows_case<'a>(
    index: &'a DocumentIndex,
    expression: &SyntaxNode,
    case: &str,
    range: TextRange,
    resolve: impl Fn(&DocumentIndex, &str) -> Option<&'a DocumentIndex>,
) -> bool {
    let offset = range.start as usize;
    bindings::has_pattern_shadow(expression, case)
        || index.symbols().iter().any(|symbol| {
            symbol.name == case
                && symbol.kind.is_value()
                && symbol.scope.start <= offset
                && offset < symbol.scope.end
        })
        || index
            .imported_symbols(offset, resolve)
            .iter()
            .any(|item| item.spelling == case && item.declaration.symbol().kind.is_value())
}

fn forwarding(
    index: &DocumentIndex,
    site: &SyntaxNode,
    receiver: ProjectedTag<'_>,
    param: Option<&SyntaxNode>,
    source: SymbolSite<'_>,
    operator: &SyntaxToken,
    value: &SyntaxToken,
) -> Option<SourceDiagnostic> {
    let kind = source.symbol().kind;
    if !matches!(kind, SymbolKind::Param | SymbolKind::State)
        || bindings::has_pattern_shadow(site, value.text())
    {
        return None;
    }
    let declaration = source.syntax()?;
    let inout = kind == SymbolKind::Param && is_inout(&declaration);
    let (key, key_range) = bindings::binding_key(site)?;
    let (accepts_route, required) = match receiver {
        ProjectedTag::Template { .. } => {
            let param = param?;
            (
                is_inout(param),
                tokens(param).any(|token| token.kind() == K::Bang),
            )
        }
        ProjectedTag::Descriptor(tag) => (bindings::writable_port(tag, &key).is_some(), false),
    };
    if !accepts_route || !(inout || required) {
        return None;
    }
    if !required {
        let parent = site.parent()?;
        let node = if site.kind() == K::Actual {
            parent.parent()?
        } else {
            parent
        };
        if node.children().any(|child| child.kind() == K::On) || bindings::read_only(node) {
            return None;
        }
    }
    let range = operator.range();
    let mut diagnostic = issue(
        index,
        SourceDiagnosticCode::MissingInoutForwarding,
        range,
        format!(
            "`{key}:` reads `{}` without passing its writer",
            value.text()
        ),
    )?;
    let source_requires_writer = inout && tokens(&declaration).any(|token| token.kind() == K::Bang);
    let (op, help) = if inout && required && !source_requires_writer {
        (
            "<=>?",
            "Use `<=>?` with an `inout!` parameter that guarantees a writer, or bind to compatible writable `state` with `<=>`",
        )
    } else if inout && !required {
        (
            "<=>?",
            "Use `<=>?` to forward the parameter’s supplied mode and commit policy",
        )
    } else {
        ("<=>", "Use `<=>` to connect writable local state")
    };
    let can_edit = (source_requires_writer || required && kind == SymbolKind::State)
        && param.is_some_and(|param| same_scalar_type(&declaration, param));
    if !required {
        diagnostic.severity = Severity::Warning;
    }
    if can_edit {
        let before = if key_range.end == range.start {
            " "
        } else {
            ""
        };
        let after = if range.end == value.range().start {
            " "
        } else {
            ""
        };
        diagnostic.suggest_edit(help, edit(range, format!("{before}{op}{after}")));
    } else {
        diagnostic.help = Some(help.into());
    }
    Some(diagnostic)
}

fn same_scalar_type(left: &SyntaxNode, right: &SyntaxNode) -> bool {
    let Some(left) = child(left, K::TypeExpr) else {
        return false;
    };
    child(right, K::TypeExpr).is_some_and(|right| {
        let kind = left.text().trim();
        kind == right.text().trim()
            && matches!(
                kind,
                "Bool"
                    | "Int"
                    | "u64"
                    | "Number"
                    | "String"
                    | "Color"
                    | "Length"
                    | "Size"
                    | "Duration"
                    | "Angle"
                    | "RowKey"
            )
    })
}

fn is_inout(param: &SyntaxNode) -> bool {
    tokens(param)
        .next()
        .is_some_and(|token| token.text() == "inout")
}

fn parameter_name(param: &SyntaxNode) -> Option<SyntaxToken> {
    tokens(&child(param, K::Name)?).find(|token| token.kind() == K::Ident)
}

fn reference_at(
    index: &DocumentIndex,
    range: TextRange,
    kind: ReferenceKind,
) -> Option<&Reference> {
    let span = bytes(range);
    let references = index.references();
    references[references.partition_point(|reference| reference.span.bytes.start < span.start)..]
        .iter()
        .take_while(|reference| reference.span.bytes.start == span.start)
        .find(|reference| reference.kind == kind && reference.span.bytes == span)
}

fn edit(range: TextRange, replacement: String) -> TextEdit {
    TextEdit {
        start: range.start as usize,
        end: range.end as usize,
        replacement,
    }
}
