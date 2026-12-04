use std::collections::{BTreeMap, BTreeSet};

use fret_data::schema::DescriptorCatalog;

use super::index::is_surface_key;
use super::*;
use crate::native::catalog::{TagScope, standard_catalog};
use crate::source::Source;

/// The physical file mappings for an observed import projection. Keys are
/// authored import paths and values are physical document URIs. The caller
/// supplies them after resolving package roots through its asset provider.
#[derive(Clone, Debug)]
pub struct NativeProjection<'a> {
    pub index: &'a NativeDocumentIndex,
    pub imports: BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeRenameDocument {
    pub document: String,
    pub revision: String,
    pub edits: Vec<TextEdit>,
}

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum NativeRenameError {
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
    Unsupported(NativeSymbolKind),
    #[error("missing import projection {0}")]
    MissingProjection(String),
}

type Identity = (usize, usize);

fn value_kind(kind: NativeSymbolKind) -> bool {
    use NativeSymbolKind as S;
    matches!(
        kind,
        S::Param | S::State | S::Computed | S::Extern | S::Action | S::Local | S::SlotBinding
    )
}

fn matches_kind(reference: NativeReferenceKind, symbol: NativeSymbolKind) -> bool {
    use NativeReferenceKind as R;
    use NativeSymbolKind as S;
    match reference {
        R::ImportAlias => symbol == S::ImportAlias,
        R::Node | R::Selector => symbol == S::Template,
        R::Value => value_kind(symbol) || symbol == S::Theme || symbol == S::Recipe,
        R::Write => value_kind(symbol),
        R::Call => symbol == S::Action || value_kind(symbol),
        R::Action => symbol == S::Action || symbol == S::Param,
        R::Handle => symbol == S::Handle,
        R::Token => symbol == S::Token,
        R::Type => false,
        R::Param => symbol == S::Param,
        R::PublicPart => symbol == S::PublicPart,
        R::PartExport => matches!(symbol, S::PrivatePart | S::PublicPart),
    }
}

fn same_namespace(a: NativeSymbolKind, b: NativeSymbolKind) -> bool {
    a == b || (value_kind(a) && value_kind(b))
}

fn visible(import: &NativeImport, index: &NativeDocumentIndex, offset: usize) -> bool {
    covers(import.scope, offset) && import.scope.end <= index.source().len()
}

struct Resolver<'a> {
    projections: &'a [NativeProjection<'a>],
    catalog: &'a DescriptorCatalog,
    scopes: &'a [TagScope],
}

impl Resolver<'_> {
    fn tag(
        &self,
        document: usize,
        offset: usize,
        name: &str,
    ) -> Result<Option<ProjectedTag<'_>>, NativeRenameError> {
        resolve_projected_tag(
            &self.projections[document],
            self.projections,
            self.catalog,
            &self.scopes[document],
            name,
            offset,
        )
        .map_err(|_| NativeRenameError::Ambiguous)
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

    fn lookup(
        &self,
        document: usize,
        offset: usize,
        qualifier: Option<&str>,
        name: &str,
        kind: NativeReferenceKind,
    ) -> Result<Option<Identity>, NativeRenameError> {
        let projection = &self.projections[document];
        let index = projection.index;
        if matches!(
            kind,
            NativeReferenceKind::Node | NativeReferenceKind::Selector
        ) {
            let qualified = qualifier.map(|alias| format!("{alias}::{name}"));
            return Ok(
                match self.tag(document, offset, qualified.as_deref().unwrap_or(name))? {
                    Some(ProjectedTag::Template { index, symbol }) => self
                        .projections
                        .iter()
                        .position(|projection| projection.index.uri() == index.uri())
                        .map(|id| (id, symbol)),
                    _ => None,
                },
            );
        }
        if qualifier.is_none() {
            let mut local: Vec<_> = index
                .symbols
                .iter()
                .enumerate()
                .filter(|(_, symbol)| {
                    symbol.name == name
                        && matches_kind(kind, symbol.kind)
                        && covers(symbol.scope, offset)
                        && (symbol.kind != NativeSymbolKind::SlotBinding
                            || self.slot_shadows(document, symbol.span.bytes))
                })
                .collect();
            local.sort_by_key(|(_, symbol)| symbol.scope.end - symbol.scope.start);
            if let Some((id, first)) = local.first() {
                if local
                    .get(1)
                    .is_some_and(|(_, symbol)| symbol.scope == first.scope)
                {
                    return Err(NativeRenameError::Ambiguous);
                }
                return Ok(Some((document, *id)));
            }
        }
        // Local values and handles do not escape the physical module; exported
        // template/theme/recipe/token declarations can enter its import scope.
        let mut candidates = BTreeSet::new();
        for import in index
            .imports
            .iter()
            .filter(|import| visible(import, index, offset) && import.alias.as_deref() == qualifier)
        {
            let Some(uri) = projection.imports.get(&import.path) else {
                continue;
            };
            for (other_id, other) in self
                .projections
                .iter()
                .enumerate()
                .filter(|(_, other)| other.index.uri() == uri)
            {
                for (id, symbol) in other.index.symbols.iter().enumerate() {
                    if symbol.exported && symbol.name == name && matches_kind(kind, symbol.kind) {
                        candidates.insert((other_id, id));
                    }
                }
            }
        }
        self.unique(candidates)
    }

    fn unique(
        &self,
        candidates: BTreeSet<Identity>,
    ) -> Result<Option<Identity>, NativeRenameError> {
        let mut candidates = candidates.into_iter();
        let Some(first) = candidates.next() else {
            return Ok(None);
        };
        if candidates.any(|second| !self.same(first, second)) {
            return Err(NativeRenameError::Ambiguous);
        }
        Ok(Some(first))
    }

    fn same(&self, a: Identity, b: Identity) -> bool {
        self.projections[a.0].index.uri() == self.projections[b.0].index.uri() && a.1 == b.1
    }

    fn resolve(
        &self,
        document: usize,
        reference: &NativeReference,
    ) -> Result<Option<Identity>, NativeRenameError> {
        use NativeReferenceKind as R;
        let offset = reference.span.bytes.start;
        let index = self.projections[document].index;
        if reference.kind == R::Value && self.slot_shadows(document, reference.span.bytes) {
            return Ok(index
                .symbols
                .iter()
                .position(|symbol| {
                    symbol.kind == NativeSymbolKind::SlotBinding && symbol.span == reference.span
                })
                .map(|id| (document, id)));
        }
        if matches!(reference.kind, R::Param | R::PublicPart | R::PartExport) {
            let Some(owner) = reference.owner.as_deref() else {
                return Ok(None);
            };
            let (qualifier, name) = owner
                .rsplit_once("::")
                .map_or((None, owner), |(alias, name)| (Some(alias), name));
            let Some((target_document, target_id)) =
                self.lookup(document, offset, qualifier, name, R::Node)?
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
                                symbol.kind == NativeSymbolKind::PrivatePart
                                    && symbol.name == reference.name
                                    && node.is_some_and(|node| node.span.bytes == symbol.scope)
                            })
                            .map(|(id, _)| (document, id))
                            .collect(),
                    );
                }
                return Ok(None);
            };
            let target = self.projections[target_document].index;
            let owner = &target.symbols[target_id];
            let candidates = target
                .symbols
                .iter()
                .enumerate()
                .filter(|(_, symbol)| {
                    symbol.name == reference.name
                        && matches_kind(
                            if reference.kind == R::PartExport {
                                R::PublicPart
                            } else {
                                reference.kind
                            },
                            symbol.kind,
                        )
                        && symbol.scope == owner.declaration.bytes
                })
                .map(|(id, _)| (target_document, id))
                .collect();
            return self.unique(candidates);
        }
        self.lookup(
            document,
            offset,
            reference.qualifier.as_deref(),
            &reference.name,
            reference.kind,
        )
    }
}

fn valid_name(kind: NativeSymbolKind, name: &str) -> bool {
    let value = || {
        name.as_bytes().first().is_some_and(u8::is_ascii_lowercase)
            && name.split('_').all(|segment| {
                !segment.is_empty()
                    && segment
                        .bytes()
                        .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit())
            })
    };
    let type_name = || {
        name.as_bytes().first().is_some_and(u8::is_ascii_uppercase)
            && name.bytes().all(|byte| byte.is_ascii_alphanumeric())
    };
    match kind {
        NativeSymbolKind::Template => value() || type_name(),
        NativeSymbolKind::Recipe => type_name(),
        NativeSymbolKind::PublicPart | NativeSymbolKind::PrivatePart | NativeSymbolKind::Token => {
            is_surface_key(name)
        }
        kind if value_kind(kind) => {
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
pub fn plan_native_rename(
    projections: &[NativeProjection<'_>],
    document: &str,
    revision: &str,
    position: Position,
    new_name: &str,
) -> Result<Vec<NativeRenameDocument>, NativeRenameError> {
    plan_native_rename_with_catalog(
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
pub fn plan_native_rename_with_catalog(
    projections: &[NativeProjection<'_>],
    catalog: &DescriptorCatalog,
    scopes: &[TagScope],
    document: &str,
    revision: &str,
    position: Position,
    new_name: &str,
) -> Result<Vec<NativeRenameDocument>, NativeRenameError> {
    use NativeSymbolKind as S;
    if scopes.len() != projections.len() {
        return Err(NativeRenameError::Conflict);
    }
    let mut revisions = BTreeMap::new();
    for projection in projections {
        let index = projection.index;
        if !index.parse().is_ok() {
            return Err(NativeRenameError::Damaged(index.uri().to_owned()));
        }
        if let Some(previous) = revisions.insert(index.uri(), index.revision())
            && previous != index.revision()
        {
            return Err(NativeRenameError::Stale(index.uri().to_owned()));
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
                .ok_or_else(|| NativeRenameError::MissingProjection(import.path.clone()))?;
            if !revisions.contains_key(uri.as_str()) {
                return Err(NativeRenameError::MissingProjection(uri.clone()));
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
            return Err(NativeRenameError::Stale(document.to_owned()));
        }
        let offset = index
            .byte_offset(position)
            .ok_or(NativeRenameError::Missing)?;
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
                .ok_or(NativeRenameError::Missing)?;
            resolver.resolve(document_id, reference)?
        }
        .ok_or(NativeRenameError::Missing)?;
        if let Some(previous) = target
            && !resolver.same(previous, found)
        {
            return Err(NativeRenameError::Conflict);
        }
        target = Some(found);
    }
    let target = target.ok_or(NativeRenameError::Missing)?;
    let target_index = projections[target.0].index;
    let declaration = &target_index.symbols[target.1];
    if target_index.symbols.iter().enumerate().any(|(id, other)| {
        id != target.1
            && other.name == declaration.name
            && other.scope == declaration.scope
            && same_namespace(other.kind, declaration.kind)
    }) {
        return Err(NativeRenameError::Ambiguous);
    }
    if matches!(
        declaration.kind,
        S::Anchor | S::Layer | S::Slot | S::SlotBinding | S::Keymap | S::Keyframes
    ) || declaration.name.contains("::")
        || (declaration.kind == S::Token && !is_surface_key(&declaration.name))
    {
        return Err(NativeRenameError::Unsupported(declaration.kind));
    }
    if !valid_name(declaration.kind, new_name) {
        return Err(NativeRenameError::InvalidName(new_name.to_owned()));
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
                    .ok_or(NativeRenameError::Missing)?;
                let owner = super::index::name(&node).ok_or(NativeRenameError::Missing)?;
                if !matches!(
                    resolver.tag(document_id, declaration.span.bytes.start, &owner)?,
                    Some(ProjectedTag::Descriptor(_))
                ) || crate::native::parts::part_control(&node, catalog, &scopes[document_id])
                    .is_some()
                {
                    return Err(NativeRenameError::Unsupported(S::PrivatePart));
                }
            }
            if index.symbols.iter().enumerate().any(|(id, other)| {
                id != target.1
                    && other.name == new_name
                    && same_namespace(declaration.kind, other.kind)
                    && (covers(declaration.scope, other.scope.start)
                        || covers(other.scope, declaration.scope.start))
            }) {
                return Err(NativeRenameError::Conflict);
            }
            let shorthand = declaration.kind == S::PublicPart
                && index.references.iter().any(|reference| {
                    reference.kind == NativeReferenceKind::PartExport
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
                && matches_kind(reference.kind, declaration.kind)
                && let Some(resolved) = resolver.resolve(document_id, reference)?
                && resolver.same(target, resolved)
            {
                let original =
                    &index.source()[reference.span.bytes.start..reference.span.bytes.end];
                if original != declaration.name {
                    return Err(NativeRenameError::Unsupported(declaration.kind));
                }
                if reference.kind == NativeReferenceKind::PartExport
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
                        return Err(NativeRenameError::Conflict);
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
            return Err(NativeRenameError::Conflict);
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
            .ok_or(NativeRenameError::Missing)?
            .index;
        let source = Source::new(uri, index.source());
        let changed = source
            .apply(index.revision(), &edits)
            .map_err(|_| NativeRenameError::Conflict)?;
        let candidate = NativeDocumentIndex::new(uri, changed.text());
        if !candidate.parse().is_ok() {
            return Err(NativeRenameError::Conflict);
        }
        changed_indexes.insert(uri, candidate);
        result.push(NativeRenameDocument {
            document: uri.to_owned(),
            revision: index.revision().to_owned(),
            edits,
        });
    }
    let candidates: Vec<_> = projections
        .iter()
        .map(|projection| NativeProjection {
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
            .map_err(|_| NativeRenameError::Conflict)?;
        if declaration.exported {
            for (id, projection) in candidates.iter().enumerate() {
                for import in projection.index.imports().iter().filter(|import| {
                    projection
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
                        .map_err(|_| NativeRenameError::Conflict)?;
                }
            }
        }
    }
    for (id, (before, after)) in projections.iter().zip(&candidates).enumerate() {
        if before.index.symbols.len() != after.index.symbols.len()
            || before.index.references.len() != after.index.references.len()
        {
            return Err(NativeRenameError::Conflict);
        }
        for (old, new) in before.index.references.iter().zip(&after.index.references) {
            let previous = resolver.resolve(id, old);
            let next = candidate.resolve(id, new);
            let same = match (previous, next) {
                (Ok(Some(previous)), Ok(Some(next))) => resolver.same(previous, next),
                (previous, next) => previous == next,
            };
            if old.kind != new.kind || !same {
                return Err(NativeRenameError::Conflict);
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
