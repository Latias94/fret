use std::collections::BTreeSet;

use fret_data::schema::{DescriptorCatalog, TagDescriptor};

use super::*;
use crate::catalog::{TagResolveError, TagScope};

// The asset loader applies the same bounds to the strict import graph.
const MAX_IMPORT_DEPTH: usize = 32;
const MAX_IMPORT_PROJECTIONS: usize = 512;

impl DocumentIndex {
    /// Visible module projections in authored order, following public edges after the first hop.
    pub fn visible_imports<'a>(
        &'a self,
        offset: usize,
        resolve: impl Fn(&DocumentIndex, &str) -> Option<&'a DocumentIndex>,
    ) -> Vec<(Option<String>, &'a DocumentIndex)> {
        let mut pending: Vec<_> = self
            .imports()
            .iter()
            .rev()
            .filter(|import| covers(import.scope, offset))
            .filter_map(|import| {
                Some((
                    resolve(self, &import.path)?,
                    import.alias.clone(),
                    vec![self.uri()],
                ))
            })
            .collect();
        let mut seen = BTreeSet::new();
        let mut visible = Vec::new();
        while let Some((index, prefix, mut path)) = pending.pop() {
            if visible.len() == MAX_IMPORT_PROJECTIONS {
                break;
            }
            if path.len() == MAX_IMPORT_DEPTH
                || path.contains(&index.uri())
                || !seen.insert((index.uri(), prefix.clone()))
            {
                continue;
            }
            path.push(index.uri());
            pending.extend(
                index
                    .imports()
                    .iter()
                    .rev()
                    .filter(|import| import.exported)
                    .filter_map(|import| {
                        let target = resolve(index, &import.path)?;
                        let name = match (&prefix, &import.alias) {
                            (Some(parent), Some(alias)) => Some(format!("{parent}::{alias}")),
                            (None, alias) | (alias, None) => alias.clone(),
                        };
                        Some((target, name, path.clone()))
                    }),
            );
            visible.push((prefix, index));
        }
        visible
    }
}

#[derive(Clone, Debug)]
pub(super) struct SlotBinding {
    pub span: ByteSpan,
    pub owner: Option<String>,
    pub explicit_alias: bool,
}

#[derive(Clone, Copy, Debug)]
pub(crate) enum ProjectedTag<'a> {
    Descriptor(&'a TagDescriptor),
    Template {
        index: &'a DocumentIndex,
        symbol: usize,
    },
}

#[derive(Debug)]
pub(crate) struct AmbiguousTag {
    pub message: String,
    pub related: Vec<Location>,
}

pub(super) fn imported_document<'a>(
    projection: &Projection<'a>,
    documents: &[Projection<'a>],
    from: &DocumentIndex,
    path: &str,
) -> Option<&'a DocumentIndex> {
    let origin = if from.uri() == projection.index.uri() {
        projection
    } else {
        documents
            .iter()
            .find(|item| item.index.uri() == from.uri())?
    };
    let uri = origin.imports.get(path)?;
    documents
        .iter()
        .find(|item| item.index.uri() == uri)
        .map(|item| item.index)
}

pub(crate) fn resolve_projected_tag<'a>(
    projection: &Projection<'a>,
    documents: &[Projection<'a>],
    catalog: &'a DescriptorCatalog,
    scope: &TagScope,
    name: &str,
    offset: usize,
) -> Result<Option<ProjectedTag<'a>>, AmbiguousTag> {
    let index = projection.index;
    let (qualifier, key) = name
        .rsplit_once("::")
        .map_or((None, name), |(alias, key)| (Some(alias), key));
    let matching = |symbol: &Symbol| symbol.kind == SymbolKind::Template && symbol.name == key;
    let mut candidates = Vec::new();
    let mut related = Vec::new();
    if qualifier.is_none() {
        candidates.extend(
            index
                .symbols()
                .iter()
                .enumerate()
                .filter(|(_, symbol)| matching(symbol))
                .map(|(id, _)| (index, id)),
        );
    }
    if candidates.is_empty() {
        let mut seen = BTreeSet::new();
        for visible in index.imported_symbols(offset, |from, path| {
            imported_document(projection, documents, from, path)
        }) {
            if visible.spelling == name && visible.declaration.symbol().kind == SymbolKind::Template
            {
                let target = visible.declaration;
                if seen.insert((target.index.uri(), target.id)) {
                    candidates.push((target.index, target.id));
                }
                let location = Location::new(index, visible.import_span);
                if !related.contains(&location) {
                    related.push(location);
                }
            }
        }
    }
    let tag = scope.resolve(catalog, name);
    if candidates.len() > 1 || !candidates.is_empty() && !matches!(tag, Ok(None)) || tag.is_err() {
        let packages = match &tag {
            Err(TagResolveError::Ambiguous { packages, .. }) => {
                packages.iter().map(String::as_str).collect::<Vec<_>>()
            }
            Ok(Some(tag)) => vec![tag.package.as_str()],
            Ok(None) => Vec::new(),
        };
        for import in index
            .imports()
            .iter()
            .filter(|import| covers(import.scope, offset) && import.alias.as_deref() == qualifier)
        {
            let resolves_to_candidate =
                if let Some(package) = scope.import_packages.get(&import.path) {
                    packages.contains(&package.as_str())
                } else if let Some(alias) = qualifier {
                    scope
                        .aliases
                        .get(alias)
                        .is_some_and(|package| packages.contains(&package.as_str()))
                } else {
                    let path = projection
                        .imports
                        .get(&import.path)
                        .map_or(import.path.as_str(), String::as_str);
                    packages.iter().any(|package| {
                        scope.imports.iter().any(|visible| visible == package)
                            && (in_package(&import.path, package) || in_package(path, package))
                    })
                };
            if resolves_to_candidate {
                let location = Location::new(index, import.span);
                if !related.contains(&location) {
                    related.push(location);
                }
            }
        }
        related.extend(
            candidates
                .iter()
                .map(|(index, id)| Location::new(index, index.symbols()[*id].span)),
        );
        let message = match tag {
            Err(error) => error.to_string(),
            Ok(Some(tag)) => format!(
                "template `{name}` conflicts with tag `{}::{}`",
                tag.package, tag.key
            ),
            Ok(None) => format!("ambiguous template `{name}`"),
        };
        return Err(AmbiguousTag { message, related });
    }
    Ok(match (candidates.pop(), tag) {
        (Some((index, symbol)), _) => Some(ProjectedTag::Template { index, symbol }),
        (_, Ok(Some(tag))) => Some(ProjectedTag::Descriptor(tag)),
        _ => None,
    })
}

fn in_package(path: &str, package: &str) -> bool {
    let path = path.strip_prefix("pkg:").unwrap_or(path);
    path == package
        || path
            .strip_prefix(package)
            .is_some_and(|tail| tail.starts_with('/'))
}
