use std::collections::BTreeSet;

use fret_data::schema::{DescriptorCatalog, TagDescriptor};

use super::*;
use crate::native::catalog::{TagResolveError, TagScope};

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
        index: &'a NativeDocumentIndex,
        symbol: usize,
    },
}

#[derive(Debug)]
pub(crate) struct AmbiguousTag {
    pub message: String,
    pub related: Vec<NativeLocation>,
}

pub(crate) fn resolve_projected_tag<'a>(
    projection: &NativeProjection<'a>,
    documents: &[NativeProjection<'a>],
    catalog: &'a DescriptorCatalog,
    scope: &TagScope,
    name: &str,
    offset: usize,
) -> Result<Option<ProjectedTag<'a>>, AmbiguousTag> {
    let index = projection.index;
    let (qualifier, key) = name
        .rsplit_once("::")
        .map_or((None, name), |(alias, key)| (Some(alias), key));
    let matching =
        |symbol: &NativeSymbol| symbol.kind == NativeSymbolKind::Template && symbol.name == key;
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
        for import in index
            .imports()
            .iter()
            .filter(|import| covers(import.scope, offset) && import.alias.as_deref() == qualifier)
        {
            let Some(uri) = projection.imports.get(&import.path) else {
                continue;
            };
            let mut found = false;
            for document in documents
                .iter()
                .filter(|document| document.index.uri() == uri)
            {
                let imported = document.index;
                for (id, _) in imported
                    .symbols()
                    .iter()
                    .enumerate()
                    .filter(|(_, symbol)| symbol.exported && matching(symbol))
                {
                    found = true;
                    if seen.insert((imported.uri(), id)) {
                        candidates.push((imported, id));
                    }
                }
            }
            if found {
                related.push(NativeLocation::new(index, import.span));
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
                let location = NativeLocation::new(index, import.span);
                if !related.contains(&location) {
                    related.push(location);
                }
            }
        }
        related.extend(
            candidates
                .iter()
                .map(|(index, id)| NativeLocation::new(index, index.symbols()[*id].span)),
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
