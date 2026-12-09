use std::{
    collections::{BTreeMap, BTreeSet},
    fmt::Write as _,
};

use fret_data::{
    asset::{AssetRef, AssetUri, PackageRoots},
    schema::DescriptorCatalog,
};
use fret_syntax::SyntaxKind as K;
use fret_tooling::{
    ByteSpan, Diagnostic, Source,
    catalog::TagScope,
    semantic::{
        DocumentIndex, ImportedSymbol, Projection, Reference, ReferenceKind as Ref,
        SymbolKind as Symbol, SymbolSite,
    },
};

#[derive(Debug)]
struct Document {
    source: Source,
    index: DocumentIndex,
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

    pub(crate) fn semantic(&self, uri: &AssetUri) -> Option<&DocumentIndex> {
        let index = self.document(uri)?;
        (index.parse().revision() == Some("1")).then_some(index)
    }

    pub(crate) fn document(&self, uri: &AssetUri) -> Option<&DocumentIndex> {
        Some(&self.documents.get(uri)?.index)
    }

    pub(crate) fn insert(&mut self, uri: AssetUri, source: Source) {
        self.remove(&uri);
        let mut tree = fret_syntax::parse(source.text());
        if tree.revision() != Some("1") {
            tree = fret_syntax::index_token_tree(source.text());
        }
        let index = DocumentIndex::from_parse(uri.as_str(), tree);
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

    pub(crate) fn importing_entries(&self, uri: &AssetUri) -> Vec<AssetUri> {
        let candidates: BTreeSet<_> = self
            .affected_by(uri)
            .into_iter()
            .filter(|candidate| {
                candidate != uri
                    && self.document(candidate).is_some_and(|index| {
                        index
                            .symbols()
                            .iter()
                            .any(|symbol| symbol.kind == Symbol::Template)
                    })
            })
            .collect();
        candidates
            .iter()
            .filter(|&candidate| {
                !self
                    .affected_by(candidate)
                    .iter()
                    .any(|higher| higher != candidate && candidates.contains(higher))
            })
            .cloned()
            .collect()
    }

    pub(crate) fn is_style_fragment(&self, uri: &AssetUri) -> bool {
        self.document(uri).is_some_and(|index| {
            !index
                .symbols()
                .iter()
                .any(|symbol| symbol.kind == Symbol::Template)
                && index
                    .parse()
                    .root()
                    .children()
                    .any(|node| matches!(node.kind(), K::SharedStyle | K::LayerBlock))
        })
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
        self.dependency_closure(std::iter::once(uri))
    }

    pub(crate) fn dependency_closure<'a>(
        &self,
        entries: impl IntoIterator<Item = &'a AssetUri>,
    ) -> BTreeSet<AssetUri> {
        let mut reachable = BTreeSet::new();
        let mut pending: Vec<_> = entries.into_iter().cloned().collect();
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

    fn imported_document(&self, from: &DocumentIndex, path: &str) -> Option<&DocumentIndex> {
        let from = self.roots.resolve(from.uri()).ok()?;
        self.semantic(&self.resolve(&from, path)?)
    }

    pub(crate) fn imported_symbols(&self, uri: &AssetUri, byte: usize) -> Vec<ImportedSymbol<'_>> {
        self.semantic(uri).map_or_else(Vec::new, |index| {
            index.imported_symbols(byte, |from, path| self.imported_document(from, path))
        })
    }

    pub(crate) fn import_candidates(
        &self,
        uri: &AssetUri,
        path: ByteSpan,
    ) -> Vec<ImportedSymbol<'_>> {
        self.semantic(uri).map_or_else(Vec::new, |index| {
            index.import_candidates(path, |from, path| self.imported_document(from, path))
        })
    }

    pub(crate) fn resolve_reference<'a>(
        &'a self,
        document: &'a DocumentIndex,
        reference: &Reference,
    ) -> Option<(SymbolSite<'a>, SymbolSite<'a>)> {
        document
            .resolve_reference(reference, |from, path| self.imported_document(from, path))
            .ok()?
    }

    pub(crate) fn projection(&self, uri: &AssetUri) -> Option<Projection<'_>> {
        let index = self.document(uri)?;
        let imports = index
            .imports()
            .iter()
            .filter_map(|import| {
                let target = self.resolve(uri, &import.path)?;
                let target = self.document(&target)?;
                Some((import.path.clone(), target.uri().to_owned()))
            })
            .collect();
        Some(Projection { index, imports })
    }

    pub(crate) fn projections(&self) -> impl Iterator<Item = (&AssetUri, Projection<'_>)> {
        self.documents
            .keys()
            .filter(|uri| self.semantic(uri).is_some())
            .filter_map(|uri| Some((uri, self.projection(uri)?)))
    }

    pub(crate) fn scope(&self, uri: &AssetUri, catalog: &DescriptorCatalog) -> TagScope {
        self.semantic(uri).map_or_else(
            || TagScope {
                package: uri.package_id().unwrap_or_default().to_owned(),
                ..TagScope::default()
            },
            |index| TagScope::for_document(index, catalog, |path| self.resolve(uri, path)),
        )
    }

    pub(crate) fn site(&self, uri: &AssetUri, byte: usize) -> Option<(&str, ByteSpan)> {
        let index = self.semantic(uri)?;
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
        let Some(owner) = self.documents.get(&target.uri) else {
            return Vec::new();
        };
        if let Some(alias) =
            owner.index.symbols().iter().find(|symbol| {
                symbol.kind == Symbol::ImportAlias && symbol.span.bytes == target.span
            })
        {
            return owner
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
        self.symbol_references(uri, byte, declaration, true)
    }

    pub(crate) fn rename_documents(&self, uri: &AssetUri, byte: usize) -> BTreeSet<AssetUri> {
        self.symbol_references(uri, byte, true, false)
            .into_iter()
            .map(|location| location.uri)
            .collect()
    }

    pub(crate) fn recovered_deprecations(&self, uri: &AssetUri) -> Vec<Diagnostic> {
        let Some(index) = self.semantic(uri) else {
            return Vec::new();
        };
        index
            .references()
            .iter()
            .filter_map(|reference| {
                if matches!(reference.kind, Ref::ImportItem | Ref::ImportAlias) {
                    return None;
                }
                let (target, _) = index
                    .resolve_reference(reference, |from, path| self.imported_document(from, path))
                    .ok()??;
                if target.index.parse().is_ok() {
                    return None;
                }
                let deprecated = target.symbol().deprecation.as_ref()?;
                let mut message = format!("`{}` is deprecated", reference.name);
                if let Some(since) = &deprecated.since {
                    let _ = write!(message, " since {since}");
                }
                if let Some(note) = &deprecated.note {
                    let _ = write!(message, ": {note}");
                }
                Some(Diagnostic::deprecated_usage(
                    index.uri(),
                    index.revision(),
                    reference.span.bytes,
                    message,
                ))
            })
            .collect()
    }

    fn symbol_references(
        &self,
        uri: &AssetUri,
        byte: usize,
        include_declaration: bool,
        follow_aliases: bool,
    ) -> Vec<Location> {
        let Some(target) = self.symbol_at_site(uri, byte, follow_aliases) else {
            return Vec::new();
        };
        let mut result = Vec::new();
        if include_declaration {
            result.push(target.clone());
        }
        for (uri, doc) in &self.documents {
            result.extend(
                doc.index
                    .references()
                    .iter()
                    .filter(|reference| {
                        self.resolve_symbol(uri, reference, follow_aliases).as_ref()
                            == Some(&target)
                    })
                    .map(|reference| location(uri, reference.span.bytes)),
            );
            if follow_aliases {
                result.extend(doc.index.symbols().iter().filter_map(|symbol| {
                    if symbol.kind != Symbol::SelectiveAlias {
                        return None;
                    }
                    let imported = doc.index.imported_item(symbol.span.bytes, |from, path| {
                        self.imported_document(from, path)
                    })?;
                    (self.symbol_location(imported.declaration)? == target)
                        .then(|| location(uri, symbol.span.bytes))
                }));
            }
        }
        result
    }

    pub(crate) fn symbol_at(&self, uri: &AssetUri, byte: usize) -> Option<Location> {
        self.symbol_at_site(uri, byte, true)
    }

    fn symbol_at_site(
        &self,
        uri: &AssetUri,
        byte: usize,
        follow_aliases: bool,
    ) -> Option<Location> {
        let index = self.semantic(uri)?;
        if let Some(symbol) = index
            .symbols()
            .iter()
            .find(|symbol| hits(symbol.span.bytes, byte))
        {
            return if follow_aliases && symbol.kind == Symbol::SelectiveAlias {
                let item = index.imported_item(symbol.span.bytes, |from, path| {
                    self.imported_document(from, path)
                })?;
                self.symbol_location(item.declaration)
            } else {
                Some(location(uri, symbol.span.bytes))
            };
        }
        self.resolve_symbol(
            uri,
            index
                .references()
                .iter()
                .find(|reference| hits(reference.span.bytes, byte))?,
            follow_aliases,
        )
    }

    fn resolve_symbol(
        &self,
        uri: &AssetUri,
        reference: &Reference,
        follow_aliases: bool,
    ) -> Option<Location> {
        let doc = self.semantic(uri)?;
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
            let target = self.resolve_symbol(uri, invocation, true)?;
            let index = self.semantic(&target.uri)?;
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
        let (declaration, binding) = self.resolve_reference(doc, reference)?;
        self.symbol_location(if follow_aliases { declaration } else { binding })
    }

    fn symbol_location(&self, site: SymbolSite<'_>) -> Option<Location> {
        Some(location(
            &self.roots.resolve(site.index.uri()).ok()?,
            site.symbol().span.bytes,
        ))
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
