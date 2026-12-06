use std::collections::{BTreeMap, BTreeSet};

use super::{DocumentIndex, K, ProjectedTag, Projection, SymbolKind, tokens};

pub(super) struct TemplateImports<'a>(BTreeMap<&'a str, Document<'a>>);

struct Document<'a> {
    index: &'a DocumentIndex,
    exports: Vec<Edge<'a>>,
}

struct Edge<'a> {
    uri: &'a str,
    alias: Option<String>,
}

impl<'a> TemplateImports<'a> {
    pub(super) fn new(projection: &'a Projection<'a>, documents: &'a [Projection<'a>]) -> Self {
        Self(
            documents
                .iter()
                .chain([projection])
                .map(|projection| {
                    let index = projection.index;
                    let exports = index
                        .parse()
                        .root()
                        .children()
                        .filter(|item| item.kind() == K::Import)
                        .filter_map(|item| {
                            let mut fields = tokens(&item);
                            if fields.next()?.text() != "export"
                                || fields.next()?.text() != "import"
                            {
                                return None;
                            }
                            let path = fret_syntax::decode_string_literal(fields.next()?.text())?;
                            let uri = projection.imports.get(&path)?;
                            let alias = fields
                                .next()
                                .filter(|token| token.text() == "as")
                                .and_then(|_| fields.next())
                                .map(|token| token.text().to_owned());
                            Some(Edge { uri, alias })
                        })
                        .collect();
                    (index.uri(), Document { index, exports })
                })
                .collect(),
        )
    }

    pub(super) fn resolve(
        &self,
        projection: &Projection<'_>,
        name: &str,
        offset: usize,
    ) -> Option<Option<ProjectedTag<'a>>> {
        let (namespace, key) = name.rsplit_once("::").unwrap_or(("", name));
        let mut pending = Vec::new();
        for import in projection
            .index
            .imports()
            .iter()
            .filter(|import| (import.scope.start..import.scope.end).contains(&offset))
        {
            if let Some(namespace) = relative_namespace(namespace, import.alias.as_deref())
                && let Some(uri) = projection.imports.get(&import.path)
            {
                pending.push((uri.as_str(), namespace));
            }
        }
        if let Some(document) = self.0.get(projection.index.uri()) {
            pending.extend(edges(&document.exports, namespace));
        }
        let mut visited = BTreeSet::new();
        let mut resolved = None;
        while let Some((uri, namespace)) = pending.pop() {
            if !visited.insert((uri, namespace)) {
                continue;
            }
            let Some(document) = self.0.get(uri) else {
                continue;
            };
            if namespace.is_empty() {
                for (symbol, declaration) in document.index.symbols().iter().enumerate() {
                    if declaration.kind == SymbolKind::Template
                        && declaration.exported
                        && declaration.name == key
                    {
                        if resolved.is_some() {
                            return None;
                        }
                        resolved = Some(ProjectedTag::Template {
                            index: document.index,
                            symbol,
                        });
                    }
                }
            }
            pending.extend(edges(&document.exports, namespace));
        }
        Some(resolved)
    }
}

fn edges<'a, 'name>(
    exports: &'a [Edge<'a>],
    namespace: &'name str,
) -> impl Iterator<Item = (&'a str, &'name str)> {
    exports.iter().filter_map(move |edge| {
        relative_namespace(namespace, edge.alias.as_deref()).map(|suffix| (edge.uri, suffix))
    })
}

fn relative_namespace<'a>(namespace: &'a str, alias: Option<&str>) -> Option<&'a str> {
    match alias {
        None => Some(namespace),
        Some(alias) if namespace == alias => Some(""),
        Some(alias) => namespace.strip_prefix(alias)?.strip_prefix("::"),
    }
}
