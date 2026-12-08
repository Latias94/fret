use std::collections::{BTreeMap, BTreeSet};

use fret_data::schema::DescriptorCatalog;

use super::index::{is_surface_key, value_name};
use super::*;
use crate::catalog::{TagScope, standard_catalog};
use crate::source::Source;

/// The physical file mappings for an observed import projection. Keys are
/// authored import paths and values are physical document URIs. The caller
/// supplies them after resolving package roots through its asset provider.
#[derive(Clone, Debug)]
pub struct Projection<'a> {
    pub index: &'a DocumentIndex,
    pub imports: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RenameDocument {
    pub document: String,
    pub revision: String,
    pub edits: Vec<TextEdit>,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum RenameError {
    #[error("document {0} is damaged")]
    Damaged(String),
    #[error("source revision changed for {0}")]
    Stale(String),
    #[error("no renameable symbol at that position")]
    Missing,
    #[error("the symbol resolves ambiguously")]
    Ambiguous,
    #[error("invalid identifier {0}")]
    InvalidName(String),
    #[error("rename conflicts with an existing declaration or projection")]
    Conflict,
    #[error("unsupported rename role {0:?}")]
    Unsupported(SymbolKind),
    #[error("missing import projection {0}")]
    MissingProjection(String),
}

type Identity = (usize, usize);

fn same_namespace(a: SymbolKind, b: SymbolKind) -> bool {
    use SymbolKind as S;
    let value = |kind: S| kind.is_value() || matches!(kind, S::Action | S::Function);
    a == b
        || a.is_type() && b.is_type()
        || value(a) && value(b)
        || a == S::SelectiveAlias
        || b == S::SelectiveAlias
}

struct Resolver<'a> {
    projections: &'a [Projection<'a>],
    catalog: &'a DescriptorCatalog,
    scopes: &'a [TagScope],
}

impl Resolver<'_> {
    fn tag(
        &self,
        document: usize,
        offset: usize,
        name: &str,
    ) -> Result<Option<ProjectedTag<'_>>, RenameError> {
        resolve_projected_tag(
            &self.projections[document],
            self.projections,
            self.catalog,
            &self.scopes[document],
            name,
            offset,
        )
        .map_err(|_| RenameError::Ambiguous)
    }

    fn slot_shadows(&self, document: usize, span: ByteSpan) -> bool {
        self.projections[document]
            .index
            .slot_bindings
            .iter()
            .find(|binding| binding.span == span)
            .is_some_and(|binding| {
                !binding.explicit_alias
                    || !binding.owner.as_deref().is_some_and(|owner| {
                        matches!(
                            self.tag(document, span.start, owner),
                            Ok(Some(ProjectedTag::Descriptor(_)))
                        )
                    })
            })
    }

    fn imported(
        &self,
        document: usize,
        from: &DocumentIndex,
        path: &str,
    ) -> Option<&DocumentIndex> {
        super::projection::imported_document(
            &self.projections[document],
            self.projections,
            from,
            path,
        )
    }

    fn identity(&self, site: SymbolSite<'_>) -> Option<Identity> {
        self.projections
            .iter()
            .position(|doc| doc.index.uri() == site.index.uri())
            .map(|document| (document, site.id))
    }

    fn unique(&self, candidates: BTreeSet<Identity>) -> Result<Option<Identity>, RenameError> {
        let mut candidates = candidates.into_iter();
        let Some(first) = candidates.next() else {
            return Ok(None);
        };
        if candidates.any(|second| !self.same(first, second)) {
            return Err(RenameError::Ambiguous);
        }
        Ok(Some(first))
    }

    fn same(&self, a: Identity, b: Identity) -> bool {
        self.projections[a.0].index.uri() == self.projections[b.0].index.uri() && a.1 == b.1
    }

    fn resolve(
        &self,
        document: usize,
        reference: &Reference,
    ) -> Result<Option<Identity>, RenameError> {
        use ReferenceKind as R;
        let offset = reference.span.bytes.start;
        let index = self.projections[document].index;
        if reference.kind == R::Value && self.slot_shadows(document, reference.span.bytes) {
            return Ok(index
                .symbols
                .iter()
                .position(|symbol| {
                    symbol.kind == SymbolKind::SlotBinding && symbol.span == reference.span
                })
                .map(|id| (document, id)));
        }
        if matches!(reference.kind, R::Param | R::PublicPart | R::PartExport) {
            let Some(owner) = reference.owner.as_deref() else {
                return Ok(None);
            };
            let Some(ProjectedTag::Template {
                index: target,
                symbol: target_id,
            }) = self.tag(document, offset, owner)?
            else {
                if reference.kind == R::PartExport {
                    let node = index
                        .constructs
                        .iter()
                        .filter(|item| {
                            item.kind == SyntaxKind::Node && hits(item.span.bytes, offset)
                        })
                        .min_by_key(|item| item.span.bytes.end - item.span.bytes.start);
                    return self.unique(
                        index
                            .symbols
                            .iter()
                            .enumerate()
                            .filter(|(_, symbol)| {
                                symbol.kind == SymbolKind::PrivatePart
                                    && symbol.name == reference.name
                                    && node.is_some_and(|node| node.span.bytes == symbol.scope)
                            })
                            .map(|(id, _)| (document, id))
                            .collect(),
                    );
                }
                return Ok(None);
            };
            let Some((target_document, _)) = self.identity(SymbolSite {
                index: target,
                id: target_id,
            }) else {
                return Ok(None);
            };
            let owner = &target.symbols[target_id];
            let candidates = target
                .symbols
                .iter()
                .enumerate()
                .filter(|(_, symbol)| {
                    symbol.name == reference.name
                        && (if reference.kind == R::PartExport {
                            R::PublicPart
                        } else {
                            reference.kind
                        })
                        .accepts(symbol.kind)
                        && symbol.scope == owner.declaration.bytes
                })
                .map(|(id, _)| (target_document, id))
                .collect();
            return self.unique(candidates);
        }
        if matches!(reference.kind, R::Node | R::Selector) {
            let qualified = reference
                .qualifier
                .as_ref()
                .map(|alias| format!("{alias}::{}", reference.name));
            if !matches!(
                self.tag(
                    document,
                    offset,
                    qualified.as_deref().unwrap_or(&reference.name)
                )?,
                Some(ProjectedTag::Template { .. })
            ) {
                return Ok(None);
            }
        }
        Ok(index
            .resolve_reference_with(
                reference,
                &|from, path| self.imported(document, from, path),
                |symbol| {
                    symbol.kind != SymbolKind::SlotBinding
                        || self.slot_shadows(document, symbol.span.bytes)
                },
            )?
            .and_then(|(_, binding)| self.identity(binding)))
    }
}

fn valid_name(kind: SymbolKind, name: &str) -> bool {
    let value = || value_name(name);
    let type_name = || {
        name.as_bytes().first().is_some_and(u8::is_ascii_uppercase)
            && name.bytes().all(|byte| byte.is_ascii_alphanumeric())
    };
    match kind {
        SymbolKind::Template => value() || type_name(),
        SymbolKind::Enum
        | SymbolKind::Record
        | SymbolKind::TypeAlias
        | SymbolKind::TypeParameter => type_name(),
        SymbolKind::EnumCase => value() || type_name(),
        SymbolKind::PublicPart | SymbolKind::PrivatePart | SymbolKind::Token => {
            is_surface_key(name)
        }
        kind if kind.is_value() || matches!(kind, SymbolKind::Function | SymbolKind::Action) => {
            let parsed = fret_syntax::parse_expr(name);
            value()
                && parsed.is_ok()
                && parsed
                    .root()
                    .children()
                    .any(|node| node.kind() == SyntaxKind::NameExpr)
        }
        _ => value(),
    }
}

/// Plan a rename over explicitly supplied physical source projections. Every
/// projection must be syntactically valid and have its exact source revision
/// represented consistently. Returned edits are pinned to their source revisions.
/// No writes occur. Semantic compilation of the candidate projections belongs to
/// the host before publication.
pub fn plan_rename(
    projections: &[Projection<'_>],
    document: &str,
    revision: &str,
    position: Position,
    new_name: &str,
) -> Result<Vec<RenameDocument>, RenameError> {
    plan_rename_with_catalog(
        projections,
        standard_catalog(),
        &vec![TagScope::default(); projections.len()],
        document,
        revision,
        position,
        new_name,
    )
}

/// Plan a rename with one descriptor scope per supplied document projection.
pub fn plan_rename_with_catalog(
    projections: &[Projection<'_>],
    catalog: &DescriptorCatalog,
    scopes: &[TagScope],
    document: &str,
    revision: &str,
    position: Position,
    new_name: &str,
) -> Result<Vec<RenameDocument>, RenameError> {
    use SymbolKind as S;
    if scopes.len() != projections.len() {
        return Err(RenameError::Conflict);
    }
    let mut revisions = BTreeMap::new();
    for projection in projections {
        let index = projection.index;
        if !index.parse().is_ok() {
            return Err(RenameError::Damaged(index.uri().to_owned()));
        }
        if let Some(previous) = revisions.insert(index.uri(), index.revision())
            && previous != index.revision()
        {
            return Err(RenameError::Stale(index.uri().to_owned()));
        }
    }
    for (projection, scope) in projections.iter().zip(scopes) {
        for import in projection.index.imports() {
            if !projection.imports.contains_key(&import.path)
                && scope.import_packages.contains_key(&import.path)
            {
                continue;
            }
            let uri = projection
                .imports
                .get(&import.path)
                .ok_or_else(|| RenameError::MissingProjection(import.path.clone()))?;
            if !revisions.contains_key(uri.as_str()) {
                return Err(RenameError::MissingProjection(uri.clone()));
            }
        }
    }
    let resolver = Resolver {
        projections,
        catalog,
        scopes,
    };
    let mut target = None;
    for (document_id, projection) in projections
        .iter()
        .enumerate()
        .filter(|(_, projection)| projection.index.uri() == document)
    {
        let index = projection.index;
        if index.revision() != revision {
            return Err(RenameError::Stale(document.to_owned()));
        }
        let offset = index.byte_offset(position).ok_or(RenameError::Missing)?;
        let declaration = index
            .symbols
            .iter()
            .position(|symbol| {
                hits(symbol.span.bytes, offset)
                    && (symbol.kind != S::SlotBinding
                        || resolver.slot_shadows(document_id, symbol.span.bytes))
            })
            .map(|id| (document_id, id));
        let found = if declaration.is_some() {
            declaration
        } else {
            let reference = index
                .references
                .iter()
                .find(|reference| hits(reference.span.bytes, offset))
                .ok_or(RenameError::Missing)?;
            resolver.resolve(document_id, reference)?
        }
        .ok_or(RenameError::Missing)?;
        if let Some(previous) = target
            && !resolver.same(previous, found)
        {
            return Err(RenameError::Conflict);
        }
        target = Some(found);
    }
    let target = target.ok_or(RenameError::Missing)?;
    let target_index = projections[target.0].index;
    let declaration = &target_index.symbols[target.1];
    if target_index.symbols.iter().enumerate().any(|(id, other)| {
        id != target.1
            && other.name == declaration.name
            && other.scope == declaration.scope
            && same_namespace(other.kind, declaration.kind)
    }) {
        return Err(RenameError::Ambiguous);
    }
    if matches!(
        declaration.kind,
        S::Anchor | S::Layer | S::Slot | S::SlotBinding | S::Keymap
    ) || declaration.name.contains("::")
        || (declaration.kind == S::Token && !is_surface_key(&declaration.name))
    {
        return Err(RenameError::Unsupported(declaration.kind));
    }
    let name_kind = if declaration.kind == S::SelectiveAlias {
        target_index
            .imported_item(declaration.span.bytes, |from, path| {
                resolver.imported(target.0, from, path)
            })
            .ok_or(RenameError::Missing)?
            .declaration
            .symbol()
            .kind
    } else {
        declaration.kind
    };
    if !valid_name(name_kind, new_name) {
        return Err(RenameError::InvalidName(new_name.to_owned()));
    }
    if declaration.kind == S::Template {
        resolver.tag(target.0, declaration.span.bytes.start, &declaration.name)?;
    }
    if declaration.name == new_name {
        return Ok(Vec::new());
    }

    let mut physical_edits: BTreeMap<&str, Vec<TextEdit>> = BTreeMap::new();
    for (document_id, projection) in projections.iter().enumerate() {
        let index = projection.index;
        let mut edits = Vec::new();
        if index.uri() == target_index.uri() {
            if declaration.kind == S::PrivatePart {
                let root = index.parse().root();
                let node = root
                    .descendants()
                    .find(|node| {
                        node.kind() == SyntaxKind::Node && bytes(node.range()) == declaration.scope
                    })
                    .ok_or(RenameError::Missing)?;
                let owner = super::index::name(&node).ok_or(RenameError::Missing)?;
                if !matches!(
                    resolver.tag(document_id, declaration.span.bytes.start, &owner)?,
                    Some(ProjectedTag::Descriptor(_))
                ) || crate::parts::part_control(&node, catalog, &scopes[document_id]).is_some()
                {
                    return Err(RenameError::Unsupported(S::PrivatePart));
                }
            }
            if index.symbols.iter().enumerate().any(|(id, other)| {
                id != target.1
                    && other.name == new_name
                    && same_namespace(declaration.kind, other.kind)
                    && (covers(declaration.scope, other.scope.start)
                        || covers(other.scope, declaration.scope.start))
            }) {
                return Err(RenameError::Conflict);
            }
            let shorthand = declaration.kind == S::PublicPart
                && index.references.iter().any(|reference| {
                    reference.kind == ReferenceKind::PartExport
                        && reference.span == declaration.span
                });
            let replacement = if shorthand {
                format!("{new_name} = {}", declaration.name)
            } else {
                new_name.to_owned()
            };
            edits.push(edit(declaration.span.bytes, &replacement));
        }
        for reference in &index.references {
            if reference.name == declaration.name
                && let Some(resolved) = resolver.resolve(document_id, reference)?
                && resolver.same(target, resolved)
            {
                let original =
                    &index.source()[reference.span.bytes.start..reference.span.bytes.end];
                let escaped_reference = matches!(
                    reference.kind,
                    ReferenceKind::Theme
                        | ReferenceKind::Keyframes
                        | ReferenceKind::Context
                        | ReferenceKind::ImportAlias
                ) && fret_syntax::decode_cooked_string_body(original)
                    .as_deref()
                    == Some(declaration.name.as_str());
                if original != declaration.name && !escaped_reference {
                    return Err(RenameError::Unsupported(declaration.kind));
                }
                if reference.kind == ReferenceKind::PartExport
                    && index
                        .symbols
                        .iter()
                        .any(|symbol| symbol.kind == S::PublicPart && symbol.span == reference.span)
                {
                    if index.uri() != target_index.uri() || reference.span != declaration.span {
                        edits.push(edit(
                            reference.span.bytes,
                            &format!("{original} = {new_name}"),
                        ));
                    } else {
                        return Err(RenameError::Conflict);
                    }
                } else {
                    edits.push(edit(reference.span.bytes, new_name));
                }
            }
        }
        edits.sort_by_key(|edit| (edit.start, edit.end));
        edits.dedup();
        if let Some(previous) = physical_edits.insert(index.uri(), edits.clone())
            && previous != edits
        {
            return Err(RenameError::Conflict);
        }
    }

    let mut result = Vec::new();
    let mut changed_indexes = BTreeMap::new();
    for (uri, edits) in physical_edits
        .into_iter()
        .filter(|(_, edits)| !edits.is_empty())
    {
        let index = projections
            .iter()
            .find(|projection| projection.index.uri() == uri)
            .ok_or(RenameError::Missing)?
            .index;
        let source = Source::new(uri, index.source());
        let changed = source
            .apply(index.revision(), &edits)
            .map_err(|_| RenameError::Conflict)?;
        let candidate = DocumentIndex::new(uri, changed.text());
        if !candidate.parse().is_ok() {
            return Err(RenameError::Conflict);
        }
        changed_indexes.insert(uri, candidate);
        result.push(RenameDocument {
            document: uri.to_owned(),
            revision: index.revision().to_owned(),
            edits,
        });
    }
    let candidates: Vec<_> = projections
        .iter()
        .map(|projection| Projection {
            index: changed_indexes
                .get(projection.index.uri())
                .unwrap_or(projection.index),
            imports: projection.imports.clone(),
        })
        .collect();
    let candidate = Resolver {
        projections: &candidates,
        catalog,
        scopes,
    };
    if declaration.kind == S::Template {
        candidate
            .tag(target.0, declaration.span.bytes.start, new_name)
            .map_err(|_| RenameError::Conflict)?;
        if declaration.exported {
            for (id, projection) in candidates.iter().enumerate() {
                for import in projection.index.imports().iter().filter(|import| {
                    import.selection.is_none()
                        && projection
                            .imports
                            .get(&import.path)
                            .is_some_and(|uri| uri == target_index.uri())
                }) {
                    let visible_name = import.alias.as_ref().map_or_else(
                        || new_name.to_owned(),
                        |alias| format!("{alias}::{new_name}"),
                    );
                    candidate
                        .tag(id, import.span.bytes.start, &visible_name)
                        .map_err(|_| RenameError::Conflict)?;
                }
            }
        }
    }
    for (id, (before, after)) in projections.iter().zip(&candidates).enumerate() {
        if before.index.symbols.len() != after.index.symbols.len()
            || before.index.references.len() != after.index.references.len()
        {
            return Err(RenameError::Conflict);
        }
        for (old, new) in before.index.references.iter().zip(&after.index.references) {
            let previous = resolver.resolve(id, old);
            let next = candidate.resolve(id, new);
            let same = match (previous, next) {
                (Ok(Some(previous)), Ok(Some(next))) => resolver.same(previous, next),
                (previous, next) => previous == next,
            };
            if old.kind != new.kind || !same {
                return Err(RenameError::Conflict);
            }
        }
    }
    Ok(result)
}

fn edit(span: ByteSpan, replacement: &str) -> TextEdit {
    TextEdit {
        start: span.start,
        end: span.end,
        replacement: replacement.to_owned(),
    }
}
