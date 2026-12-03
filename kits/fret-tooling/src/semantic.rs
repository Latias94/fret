//! Source-oriented workspace indexing shared by authoring tools.
//!
//! Documents and edit positions use the same normalized logical URIs and UTF-8 byte spans as
//! the asset loader. Callers supply source snapshots, including any unsaved overlays.

mod assist;
mod document;
mod rename;
mod syntax;

use std::{
    borrow::Cow,
    cell::OnceCell,
    cmp::Reverse,
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use fret_data::asset::{AssetUri, PackageRoots};

use crate::{
    ByteSpan, Source,
    diagnostics::{palette_package, palette_uris},
};
use document::{Document, Role, Site};

pub use assist::{Completion, CompletionKind, Hover};
pub use rename::{RenameError, RenamePlan};

/// An authored range in a workspace or package source.
#[derive(Debug, Clone, PartialEq, Eq, PartialOrd, Ord)]
pub struct Location {
    pub uri: AssetUri,
    pub span: ByteSpan,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Kind {
    Import,
    Alias,
    Template,
    Class,
    Token,
    Path,
    Parameter,
    Slot,
}

/// An index of authored declarations, references, and source revisions.
#[derive(Debug, Clone)]
pub struct SemanticIndex {
    roots: PackageRoots,
    documents: BTreeMap<AssetUri, Arc<Document>>,
    dependents: BTreeMap<AssetUri, BTreeSet<AssetUri>>,
}

impl SemanticIndex {
    pub fn new(roots: PackageRoots) -> Self {
        Self {
            roots,
            documents: BTreeMap::new(),
            dependents: BTreeMap::new(),
        }
    }

    pub fn source(&self, uri: &AssetUri) -> Option<&Source> {
        self.documents.get(uri).map(|document| &document.source)
    }

    /// Updates the document and its outgoing import edges as one source revision.
    pub fn insert(&mut self, uri: AssetUri, source: Source) {
        if self
            .source(&uri)
            .is_some_and(|old| old.version() == source.version())
        {
            return;
        }
        self.remove(&uri);
        let document = Document::new(source, &uri, &self.roots);
        for import in &document.imports {
            self.dependents
                .entry(import.target.clone())
                .or_default()
                .insert(uri.clone());
        }
        self.documents.insert(uri, Arc::new(document));
    }

    pub fn remove(&mut self, uri: &AssetUri) {
        if let Some(document) = self.documents.remove(uri) {
            for import in &document.imports {
                if let Some(owners) = self.dependents.get_mut(&import.target) {
                    owners.remove(uri);
                    if owners.is_empty() {
                        self.dependents.remove(&import.target);
                    }
                }
            }
        }
    }

    pub fn import_targets(&self, uri: &AssetUri) -> impl Iterator<Item = &AssetUri> {
        self.documents
            .get(uri)
            .into_iter()
            .flat_map(|doc| doc.imports.iter().map(|import| &import.target))
    }

    /// Palette sources supplied by a registry when a package is imported.
    pub fn companion_palettes(&self, uri: &AssetUri) -> impl Iterator<Item = AssetUri> + '_ {
        palette_package(uri)
            .map(palette_uris)
            .into_iter()
            .flatten()
            .filter_map(|name| self.roots.resolve(&name).ok())
    }

    /// Includes the changed source and transitive importers, including edges to missing files.
    pub fn affected_by(&self, uri: &AssetUri) -> BTreeSet<AssetUri> {
        let mut affected = BTreeSet::new();
        let mut pending = vec![uri];
        while let Some(uri) = pending.pop() {
            if affected.insert(uri.clone()) {
                pending.extend(self.dependents.get(uri).into_iter().flatten());
            }
        }
        affected
    }

    /// First import statement on a route to the affected source, for contextual diagnostics.
    pub fn import_span(&self, from: &AssetUri, target: &AssetUri) -> Option<ByteSpan> {
        let affected = self.affected_by(target);
        self.documents
            .get(from)?
            .imports
            .iter()
            .find(|import| affected.contains(&import.target))
            .map(|import| import.path)
    }

    pub fn definitions(&self, uri: &AssetUri, byte: usize) -> Vec<Location> {
        let Some((_, site)) = self.site_at(uri, byte) else {
            return Vec::new();
        };
        let targets = self.resolver(uri).resolve(site).locations;
        if site.kind != Kind::Alias {
            return targets;
        }
        targets
            .iter()
            .filter_map(|location| {
                let target = self
                    .documents
                    .get(&location.uri)?
                    .imports
                    .iter()
                    .find(|import| {
                        import
                            .alias
                            .as_ref()
                            .is_some_and(|(_, span)| *span == location.span)
                    })?
                    .target
                    .clone();
                self.source(&target)?;
                Some(Location {
                    uri: target,
                    span: ByteSpan::default(),
                })
            })
            .collect()
    }

    pub fn references(
        &self,
        uri: &AssetUri,
        byte: usize,
        include_declaration: bool,
    ) -> Vec<Location> {
        let Some((_, site)) = self.site_at(uri, byte) else {
            return Vec::new();
        };
        let targets = self.resolver(uri).resolve(site).locations;
        let mut references = BTreeSet::new();
        if include_declaration {
            references.extend(targets.iter().cloned());
        }
        if !targets.is_empty() {
            self.visit_uses(site.kind, |file, span, resolved| {
                if intersects(&targets, resolved) {
                    references.insert(Location {
                        uri: file.clone(),
                        span,
                    });
                }
            });
        }
        references.into_iter().collect()
    }

    fn visit_uses(&self, kind: Kind, mut visit: impl FnMut(&AssetUri, ByteSpan, &[Location])) {
        for (uri, doc) in &self.documents {
            let uses = || {
                doc.sites
                    .iter()
                    .filter(|site| !site.declared() && compatible(kind, site.kind))
            };
            if uses().next().is_none() {
                continue;
            }
            let resolver = self.resolver(uri);
            for site in uses() {
                let resolved = resolver.resolve(site);
                visit(uri, resolved.span, &resolved.locations);
            }
        }
    }

    fn site_at(&self, uri: &AssetUri, byte: usize) -> Option<(&Document, &Site)> {
        let doc = self.documents.get(uri)?;
        let byte = byte + usize::from(doc.source.text().as_bytes().get(byte) == Some(&b'$'));
        let index = doc.sites.partition_point(|site| site.span.start <= byte);
        let site = doc.sites[..index]
            .iter()
            .rev()
            .find(|site| byte <= site.span.end)?;
        Some((doc, site))
    }

    fn resolver<'a>(&'a self, uri: &'a AssetUri) -> Resolver<'a> {
        Resolver {
            index: self,
            uri,
            visible: self.visibility(uri),
            palette_tokens: OnceCell::new(),
        }
    }

    fn visibility<'a>(&'a self, uri: &'a AssetUri) -> Vec<Projection<'a>> {
        let mut visible = Vec::new();
        let mut seen = BTreeSet::new();
        let mut pending = vec![(
            Projection {
                uri,
                namespace: String::new(),
                theme: None,
            },
            Vec::new(),
        )];
        while let Some((projection, mut ancestry)) = pending.pop() {
            if ancestry.len() >= 32
                || seen.len() >= 512
                || ancestry.contains(&projection.uri)
                || !seen.insert((
                    projection.uri,
                    projection.namespace.clone(),
                    projection.theme.clone(),
                ))
            {
                continue;
            }
            ancestry.push(projection.uri);
            if let Some(doc) = self.documents.get(projection.uri) {
                for import in doc.imports.iter().rev() {
                    if projection.theme.is_some() && import.theme.is_some() {
                        continue;
                    }
                    let namespace = import.alias.as_ref().map_or_else(
                        || projection.namespace.clone(),
                        |(alias, _)| qualify(&projection.namespace, alias),
                    );
                    pending.push((
                        Projection {
                            uri: &import.target,
                            namespace,
                            theme: projection.theme.clone().or_else(|| {
                                import
                                    .theme
                                    .as_ref()
                                    .map(|theme| qualify(&projection.namespace, theme))
                            }),
                        },
                        ancestry.clone(),
                    ));
                }
            }
            visible.push(projection);
        }
        visible
    }
}

#[derive(Debug)]
struct Projection<'a> {
    uri: &'a AssetUri,
    namespace: String,
    theme: Option<String>,
}

#[derive(Debug)]
struct Resolver<'a> {
    index: &'a SemanticIndex,
    uri: &'a AssetUri,
    visible: Vec<Projection<'a>>,
    palette_tokens: OnceCell<BTreeMap<String, Vec<Location>>>,
}

#[derive(Debug)]
struct Resolved {
    locations: Vec<Location>,
    span: ByteSpan,
}

impl Resolver<'_> {
    fn resolve(&self, site: &Site) -> Resolved {
        let mut span = site.span;
        let mut locations = match &site.role {
            Role::Declaration { .. } => self.declaration(site),
            Role::Import(target) => self
                .index
                .source(target)
                .map(|_| Location {
                    uri: target.clone(),
                    span: ByteSpan::default(),
                })
                .into_iter()
                .collect(),
            Role::Member(template) => self
                .members(template, site.kind, span.start)
                .into_iter()
                .filter(|(_, field)| field.name == site.name)
                .map(|(file, field)| location(file, field))
                .collect(),
            Role::Reference => match self.scoped(site) {
                Some(resolved) => {
                    span = resolved.span;
                    resolved.locations
                }
                None => self.named(site.kind, &site.name, span.start),
            },
        };
        if locations.is_empty() && site.kind == Kind::Path {
            for &(end, prefix) in &site.prefixes {
                locations = self.named(Kind::Path, &site.name[..end], span.start);
                if !locations.is_empty() {
                    span = prefix;
                    break;
                }
            }
        }
        locations.sort();
        locations.dedup();
        Resolved { locations, span }
    }

    fn declaration(&self, site: &Site) -> Vec<Location> {
        if !matches!(site.kind, Kind::Class | Kind::Token) {
            return vec![location(self.uri, site)];
        }
        self.index.documents[self.uri]
            .sites
            .iter()
            .filter(|candidate| {
                candidate.declared()
                    && candidate.kind == site.kind
                    && candidate.name == site.name
                    && candidate.scope() == site.scope()
                    && candidate.theme() == site.theme()
            })
            .map(|candidate| location(self.uri, candidate))
            .collect()
    }

    fn named(&self, kind: Kind, name: &str, byte: usize) -> Vec<Location> {
        let themes = self.active_themes(byte);
        if kind == Kind::Alias {
            let imports = self.visible.iter().flat_map(|projection| {
                self.index
                    .documents
                    .get(projection.uri)
                    .into_iter()
                    .flat_map(|doc| &doc.imports)
                    .filter_map(|import| {
                        let (alias, span) = import.alias.as_ref()?;
                        if qualify(&projection.namespace, alias) != name
                            || projection.theme.is_some() && import.theme.is_some()
                        {
                            return None;
                        }
                        let themed = projection.declaration_theme(import.theme.as_deref());
                        Some((
                            theme_rank(&themes, themed.as_deref())?,
                            Location {
                                uri: projection.uri.clone(),
                                span: *span,
                            },
                        ))
                    })
            });
            let closest = imports.clone().map(|(rank, _)| rank).min();
            return imports
                .filter_map(|(rank, loc)| (Some(rank) == closest).then_some(loc))
                .collect();
        }
        let mut visible: Vec<_> = self
            .declarations(kind, byte)
            .into_iter()
            .filter(|(projection, site)| {
                site.scope().is_none() && self.visible_name(kind, projection, site) == name
            })
            .collect();
        if matches!(kind, Kind::Template | Kind::Path)
            && visible
                .iter()
                .any(|(projection, _)| projection.uri == self.uri)
        {
            visible.retain(|(projection, _)| projection.uri == self.uri);
        }
        if kind == Kind::Token {
            if visible.is_empty() {
                return self.palette_tokens().get(name).cloned().unwrap_or_default();
            }
            let rank = |projection: &Projection<'_>, site: &Site| {
                theme_rank(
                    &themes,
                    projection.declaration_theme(site.theme()).as_deref(),
                )
            };
            let closest = visible.iter().filter_map(|(p, s)| rank(p, s)).min();
            visible.retain(|(p, s)| rank(p, s) == closest);
        }
        visible
            .into_iter()
            .map(|(projection, site)| location(projection.uri, site))
            .collect()
    }

    fn scoped(&self, reference: &Site) -> Option<Resolved> {
        let local = self.index.documents[self.uri]
            .sites
            .iter()
            .filter_map(|site| {
                let scope = site.scope()?;
                if !compatible(reference.kind, site.kind) || !contains(scope, reference.span.start)
                {
                    return None;
                }
                let span = if site.name == reference.name {
                    reference.span
                } else {
                    reference.prefixes.iter().find_map(|&(end, span)| {
                        (site.name == reference.name[..end]).then_some(span)
                    })?
                };
                Some((site, scope, span))
            });
        let (_, closest, span) = local
            .clone()
            .min_by_key(|(_, scope, span)| (scope.end - scope.start, Reverse(span.end)))?;
        let locations = local
            .filter(|&(_, scope, matched)| scope == closest && matched == span)
            .map(|(site, _, _)| location(self.uri, site))
            .collect();
        Some(Resolved { locations, span })
    }

    fn active_themes(&self, byte: usize) -> Vec<&str> {
        self.index.documents[self.uri]
            .themes
            .iter()
            .rev()
            .filter_map(|(scope, theme)| contains(*scope, byte).then_some(theme.as_str()))
            .collect()
    }

    fn visible_name(&self, kind: Kind, projection: &Projection<'_>, site: &Site) -> String {
        let extern_path = kind == Kind::Path
            && self
                .declaring_node(projection.uri, site)
                .is_some_and(|node| node.tag == "extern");
        if kind == Kind::Class || extern_path {
            site.name.clone()
        } else {
            qualify(&projection.namespace, &site.name)
        }
    }

    fn declarations(&self, kind: Kind, byte: usize) -> Vec<(&Projection<'_>, &Site)> {
        let themes = self.active_themes(byte);
        self.visible
            .iter()
            .filter(|projection| {
                projection.theme.is_none() || matches!(kind, Kind::Token | Kind::Class)
            })
            .flat_map(|projection| {
                let themes = &themes;
                self.index
                    .documents
                    .get(projection.uri)
                    .into_iter()
                    .flat_map(|doc| &doc.sites)
                    .filter(move |site| {
                        let Role::Declaration {
                            scope, exported, ..
                        } = site.role
                        else {
                            return false;
                        };
                        compatible(kind, site.kind)
                            && theme_rank(
                                themes,
                                projection.declaration_theme(site.theme()).as_deref(),
                            )
                            .is_some()
                            && scope.is_none_or(|scope| {
                                projection.uri == self.uri && contains(scope, byte)
                            })
                            && (projection.uri == self.uri
                                || !matches!(kind, Kind::Template | Kind::Class)
                                || exported)
                    })
                    .map(move |site| (projection, site))
            })
            .collect()
    }

    fn members(&self, template: &str, kind: Kind, byte: usize) -> Vec<(&AssetUri, &Site)> {
        let targets = self.named(Kind::Template, template, byte);
        let mut members = Vec::new();
        for target in targets {
            let Some((doc, site)) = self.index.site_at(&target.uri, target.span.start) else {
                continue;
            };
            let Role::Declaration { node, .. } = site.role else {
                continue;
            };
            let Some((file, _)) = self.index.documents.get_key_value(&target.uri) else {
                continue;
            };
            members.extend(
                doc.sites
                    .iter()
                    .filter(|site| site.kind == kind && site.scope() == Some(node))
                    .map(|site| (file, site)),
            );
        }
        members
    }

    fn declaring_node(&self, file: &AssetUri, site: &Site) -> Option<&fret_data::BlueprintNode> {
        let Role::Declaration { node, .. } = site.role else {
            return None;
        };
        self.index.documents.get(file)?.node(node)
    }

    fn palette_tokens(&self) -> &BTreeMap<String, Vec<Location>> {
        self.palette_tokens.get_or_init(|| {
            let packages: BTreeSet<_> = self
                .visible
                .iter()
                .filter_map(|projection| {
                    Some((
                        palette_package(projection.uri)?,
                        projection.namespace.as_str(),
                    ))
                })
                .collect();
            let mut tokens = BTreeMap::<_, Vec<_>>::new();
            for (package, namespace) in packages {
                let [light, dark] = palette_uris(package).map(|name| {
                    let uri = self.index.roots.resolve(&name).ok()?;
                    let (uri, doc) = self.index.documents.get_key_value(&uri)?;
                    Some((uri, doc))
                });
                let Some(((light_uri, light), (dark_uri, dark))) = light.zip(dark) else {
                    continue;
                };
                if !light.complete || !dark.complete {
                    continue;
                }
                let dark: BTreeMap<_, _> = dark
                    .top_level_tokens()
                    .map(|site| (site.name.as_str(), site))
                    .collect();
                for site in light.top_level_tokens() {
                    if let Some(dark) = dark.get(site.name.as_str()) {
                        tokens
                            .entry(qualify(namespace, &site.name))
                            .or_default()
                            .extend([location(light_uri, site), location(dark_uri, dark)]);
                    }
                }
            }
            tokens
        })
    }
}

impl Projection<'_> {
    fn declaration_theme<'a>(&'a self, theme: Option<&'a str>) -> Option<Cow<'a, str>> {
        self.theme.as_deref().map(Cow::Borrowed).or_else(|| {
            theme.map(|theme| {
                if self.namespace.is_empty() {
                    Cow::Borrowed(theme)
                } else {
                    Cow::Owned(qualify(&self.namespace, theme))
                }
            })
        })
    }
}

fn theme_rank(themes: &[&str], theme: Option<&str>) -> Option<usize> {
    match theme {
        Some(theme) if !themes.is_empty() => themes.iter().position(|active| *active == theme),
        _ => Some(themes.len()),
    }
}

fn location(uri: &AssetUri, site: &Site) -> Location {
    Location {
        uri: uri.clone(),
        span: site.span,
    }
}

fn contains(span: ByteSpan, byte: usize) -> bool {
    span.start <= byte && byte <= span.end
}

fn compatible(kind: Kind, candidate: Kind) -> bool {
    kind == candidate
        || matches!(
            (kind, candidate),
            (Kind::Path, Kind::Parameter) | (Kind::Parameter, Kind::Path)
        )
}

fn intersects(a: &[Location], b: &[Location]) -> bool {
    a.iter().any(|loc| b.contains(loc))
}

fn qualify(namespace: &str, name: &str) -> String {
    if namespace.is_empty() {
        name.to_owned()
    } else {
        format!("{namespace}::{name}")
    }
}

fn tail(name: &str) -> &str {
    name.rsplit("::").next().unwrap_or(name)
}
