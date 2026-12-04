use std::collections::{BTreeMap, BTreeSet};

use fret_data::{
    asset::{AssetRef, AssetUri, PackageRoots},
    schema::DescriptorCatalog,
};
use fret_tooling::{
    ByteSpan, Source,
    native::{
        NativeDocumentIndex,
        catalog::TagScope,
        semantic::{
            NativeProjection, NativeReference, NativeReferenceKind as Ref, NativeSymbol,
            NativeSymbolKind as Symbol,
        },
    },
};

#[derive(Debug)]
struct Document {
    source: Source,
    index: NativeDocumentIndex,
    imports: Vec<(AssetUri, ByteSpan)>,
}

#[derive(Debug)]
pub(crate) struct Index {
    roots: PackageRoots,
    documents: BTreeMap<AssetUri, Document>,
    dependents: BTreeMap<AssetUri, BTreeSet<AssetUri>>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Location {
    pub(crate) uri: AssetUri,
    pub(crate) span: ByteSpan,
}

impl Index {
    pub(crate) fn new(roots: PackageRoots) -> Self {
        Self {
            roots,
            documents: BTreeMap::new(),
            dependents: BTreeMap::new(),
        }
    }

    pub(crate) fn source(&self, uri: &AssetUri) -> Option<&Source> {
        Some(&self.documents.get(uri)?.source)
    }

    pub(crate) fn native(&self, uri: &AssetUri) -> Option<&NativeDocumentIndex> {
        Some(&self.documents.get(uri)?.index)
    }

    pub(crate) fn insert(&mut self, uri: AssetUri, source: Source) {
        self.remove(&uri);
        let index = NativeDocumentIndex::new(uri.as_str(), source.text());
        let imports: Vec<_> = index
            .imports()
            .iter()
            .filter_map(|import| Some((self.resolve(&uri, &import.path)?, import.span.bytes)))
            .collect();
        for (target, _) in &imports {
            self.dependents
                .entry(target.clone())
                .or_default()
                .insert(uri.clone());
        }
        self.documents.insert(
            uri,
            Document {
                source,
                index,
                imports,
            },
        );
    }

    pub(crate) fn remove(&mut self, uri: &AssetUri) {
        if let Some(previous) = self.documents.remove(uri) {
            for (target, _) in previous.imports {
                if let Some(importers) = self.dependents.get_mut(&target) {
                    importers.remove(uri);
                    if importers.is_empty() {
                        self.dependents.remove(&target);
                    }
                }
            }
        }
    }

    fn resolve(&self, from: &AssetUri, path: &str) -> Option<AssetUri> {
        self.roots
            .resolve_ref(from, &AssetRef::new(path).ok()?)
            .ok()
    }

    pub(crate) fn import_targets(&self, uri: &AssetUri) -> impl Iterator<Item = &AssetUri> {
        self.documents
            .get(uri)
            .into_iter()
            .flat_map(|doc| doc.imports.iter().map(|(uri, _)| uri))
    }

    pub(crate) fn affected_by(&self, uri: &AssetUri) -> BTreeSet<AssetUri> {
        let mut affected = BTreeSet::new();
        let mut pending = vec![uri.clone()];
        while let Some(uri) = pending.pop() {
            if affected.insert(uri.clone()) {
                pending.extend(self.dependents.get(&uri).into_iter().flatten().cloned());
            }
        }
        affected
    }

    pub(crate) fn import_span(&self, from: &AssetUri, target: &AssetUri) -> Option<ByteSpan> {
        let affected = self.affected_by(target);
        self.documents
            .get(from)?
            .imports
            .iter()
            .find_map(|(uri, span)| affected.contains(uri).then_some(*span))
    }

    pub(crate) fn dependencies(&self, uri: &AssetUri) -> BTreeSet<AssetUri> {
        let mut reachable = BTreeSet::new();
        let mut pending = vec![uri.clone()];
        while let Some(target) = pending.pop() {
            if reachable.insert(target.clone()) {
                pending.extend(self.import_targets(&target).cloned());
            }
        }
        reachable
    }

    pub(crate) fn import_at(&self, uri: &AssetUri, byte: usize) -> Option<(&AssetUri, ByteSpan)> {
        self.documents
            .get(uri)?
            .imports
            .iter()
            .find(|(_, span)| hits(*span, byte))
            .map(|(uri, span)| (uri, *span))
    }

    pub(crate) fn import_sites<'a>(
        &'a self,
        target: &'a AssetUri,
    ) -> impl Iterator<Item = (&'a AssetUri, ByteSpan)> {
        self.dependents
            .get(target)
            .into_iter()
            .flatten()
            .flat_map(move |uri| {
                self.documents[uri]
                    .imports
                    .iter()
                    .filter_map(move |(import, span)| (import == target).then_some((uri, *span)))
            })
    }

    pub(crate) fn visible_imports<'a>(
        &'a self,
        uri: &'a AssetUri,
        byte: usize,
    ) -> impl Iterator<Item = (Option<&'a str>, &'a NativeDocumentIndex)> {
        self.native(uri).into_iter().flat_map(move |index| {
            index.imports().iter().filter_map(move |import| {
                if !hits(import.scope, byte) {
                    return None;
                }
                let target = self.resolve(uri, &import.path)?;
                Some((import.alias.as_deref(), self.native(&target)?))
            })
        })
    }

    pub(crate) fn projection(&self, uri: &AssetUri) -> Option<NativeProjection<'_>> {
        let index = self.native(uri)?;
        let imports = index
            .imports()
            .iter()
            .filter_map(|import| {
                let target = self.resolve(uri, &import.path)?;
                let target = self.native(&target)?;
                Some((import.path.clone(), target.uri().to_owned()))
            })
            .collect();
        Some(NativeProjection { index, imports })
    }

    pub(crate) fn projections(&self) -> impl Iterator<Item = (&AssetUri, NativeProjection<'_>)> {
        self.documents
            .keys()
            .filter_map(|uri| Some((uri, self.projection(uri)?)))
    }

    pub(crate) fn scope(&self, uri: &AssetUri, catalog: &DescriptorCatalog) -> TagScope {
        let mut scope = TagScope {
            package: uri.package_id().unwrap_or_default().to_owned(),
            ..TagScope::default()
        };
        if let Some(index) = self.native(uri) {
            for import in index.imports() {
                let Some(target) = self.resolve(uri, &import.path) else {
                    continue;
                };
                let Some(package) = target.package_id() else {
                    continue;
                };
                if !catalog.iter().any(|tag| tag.package == package) {
                    continue;
                }
                scope
                    .import_packages
                    .insert(import.path.clone(), package.to_owned());
                if let Some(alias) = &import.alias {
                    scope.aliases.insert(alias.clone(), package.to_owned());
                } else if !scope.imports.iter().any(|item| item == package) {
                    scope.imports.push(package.to_owned());
                }
            }
        }
        scope
    }

    pub(crate) fn site(&self, uri: &AssetUri, byte: usize) -> Option<(&str, ByteSpan)> {
        let index = self.native(uri)?;
        index
            .symbols()
            .iter()
            .find(|symbol| hits(symbol.span.bytes, byte))
            .map(|symbol| (symbol.name.as_str(), symbol.span.bytes))
            .or_else(|| {
                index
                    .references()
                    .iter()
                    .find(|reference| hits(reference.span.bytes, byte))
                    .map(|reference| (reference.name.as_str(), reference.span.bytes))
            })
    }

    pub(crate) fn definitions(&self, uri: &AssetUri, byte: usize) -> Vec<Location> {
        let Some(doc) = self.documents.get(uri) else {
            return Vec::new();
        };
        if let Some((target, _)) = doc.imports.iter().find(|(_, span)| hits(*span, byte)) {
            return vec![Location {
                uri: target.clone(),
                span: ByteSpan::default(),
            }];
        }
        let Some(target) = self.symbol_at(uri, byte) else {
            return Vec::new();
        };
        if let Some(alias) = doc.index.symbols().iter().find(|symbol| {
            target.uri == *uri
                && symbol.kind == Symbol::ImportAlias
                && symbol.span.bytes == target.span
        }) {
            return doc
                .imports
                .iter()
                .find(|(_, span)| hits(alias.declaration.bytes, span.start))
                .map(|(uri, _)| location(uri, ByteSpan::default()))
                .into_iter()
                .collect();
        }
        vec![target]
    }

    pub(crate) fn references(
        &self,
        uri: &AssetUri,
        byte: usize,
        declaration: bool,
    ) -> Vec<Location> {
        let Some(target) = self.symbol_at(uri, byte) else {
            return Vec::new();
        };
        let mut result = Vec::new();
        if declaration {
            result.push(target.clone());
        }
        for (uri, doc) in &self.documents {
            result.extend(
                doc.index
                    .references()
                    .iter()
                    .filter(|reference| {
                        self.resolve_symbol(uri, reference).as_ref() == Some(&target)
                    })
                    .map(|reference| location(uri, reference.span.bytes)),
            );
        }
        result
    }

    fn symbol_at(&self, uri: &AssetUri, byte: usize) -> Option<Location> {
        let index = self.native(uri)?;
        if let Some(symbol) = index
            .symbols()
            .iter()
            .find(|symbol| hits(symbol.span.bytes, byte))
        {
            return Some(location(uri, symbol.span.bytes));
        }
        self.resolve_symbol(
            uri,
            index
                .references()
                .iter()
                .find(|reference| hits(reference.span.bytes, byte))?,
        )
    }

    fn resolve_symbol(&self, uri: &AssetUri, reference: &NativeReference) -> Option<Location> {
        let doc = self.native(uri)?;
        let byte = reference.span.bytes.start;
        if reference.kind == Ref::Param {
            let (_, invocation) = doc
                .constructs()
                .iter()
                .filter(|item| hits(item.span.bytes, byte))
                .filter_map(|item| {
                    let head = item.name_span?.bytes;
                    let tag = doc.references().iter().find(|candidate| {
                        candidate.kind == Ref::Node
                            && candidate.span.bytes.start >= head.start
                            && candidate.span.bytes.end == head.end
                    })?;
                    Some((item.span.bytes.end - item.span.bytes.start, tag))
                })
                .min_by_key(|(width, _)| *width)?;
            let target = self.resolve_symbol(uri, invocation)?;
            let index = self.native(&target.uri)?;
            let template = index.symbols().iter().find(|symbol| {
                symbol.kind == Symbol::Template && symbol.span.bytes == target.span
            })?;
            let mut params = index.symbols().iter().filter(|symbol| {
                symbol.kind == Symbol::Param
                    && symbol.name == reference.name
                    && symbol.scope == template.declaration.bytes
            });
            let param = params.next()?;
            return params
                .next()
                .is_none()
                .then(|| location(&target.uri, param.span.bytes));
        }
        let matches = |symbol: &&NativeSymbol| {
            symbol.name == reference.name && matches_role(reference.kind, symbol.kind)
        };
        if reference.qualifier.is_none() {
            let mut candidates = doc
                .symbols()
                .iter()
                .filter(matches)
                .filter(|symbol| hits(symbol.scope, byte));
            if let Some(first) = candidates.next() {
                let (best, unique) = candidates.fold((first, true), |(best, unique), next| {
                    let width = |symbol: &NativeSymbol| symbol.scope.end - symbol.scope.start;
                    match width(next).cmp(&width(best)) {
                        std::cmp::Ordering::Less => (next, true),
                        std::cmp::Ordering::Equal => (best, false),
                        std::cmp::Ordering::Greater => (best, unique),
                    }
                });
                return unique.then(|| location(uri, best.span.bytes));
            }
        }
        let mut result = None;
        for import in doc
            .imports()
            .iter()
            .filter(|import| import.alias == reference.qualifier && hits(import.scope, byte))
        {
            let Some(target) = self.resolve(uri, &import.path) else {
                continue;
            };
            let Some(index) = self.native(&target) else {
                continue;
            };
            for symbol in index
                .symbols()
                .iter()
                .filter(matches)
                .filter(|symbol| symbol.exported || symbol.kind == Symbol::Token)
            {
                let next = location(&target, symbol.span.bytes);
                if result.as_ref().is_some_and(|previous| previous != &next) {
                    return None;
                }
                result = Some(next);
            }
        }
        result
    }
}

fn location(uri: &AssetUri, span: ByteSpan) -> Location {
    Location {
        uri: uri.clone(),
        span,
    }
}

fn hits(span: ByteSpan, byte: usize) -> bool {
    span.start <= byte && byte <= span.end
}

fn matches_role(reference: Ref, symbol: Symbol) -> bool {
    let value = matches!(
        symbol,
        Symbol::Param
            | Symbol::State
            | Symbol::Computed
            | Symbol::Extern
            | Symbol::Local
            | Symbol::SlotBinding
    );
    match reference {
        Ref::ImportAlias => symbol == Symbol::ImportAlias,
        Ref::Node | Ref::Selector => symbol == Symbol::Template,
        Ref::Value | Ref::Write => value,
        Ref::Call | Ref::Action => value || symbol == Symbol::Action,
        Ref::Handle => symbol == Symbol::Handle,
        Ref::Token => symbol == Symbol::Token,
        Ref::Type | Ref::Param | Ref::PublicPart | Ref::PartExport => false,
    }
}
