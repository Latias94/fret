use std::borrow::Cow;

use rustc_hash::{FxHashMap, FxHashSet};
use smol_str::{SmolStr, format_smolstr};

use super::{SymbolKind, Visibility};
use crate::asset::{AssetUri, ImportEdge};
use crate::blueprint::{BlueprintNode, Parsed, SourceSpan, UiBlueprint, invalid};
use crate::value::is_system_token;
#[cfg(feature = "source")]
use crate::{
    asset::conflict,
    blueprint::{BlueprintError, PropExpr},
    expr::{parse_body, query_path},
};

/// The data-store addresses of resolved declarations, indexed by projected source identity.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct TokenLinks {
    paths: FxHashMap<SourceSpan, SmolStr>,
    shadowed: FxHashSet<SourceSpan>,
    override_targets: FxHashMap<SourceSpan, SourceSpan>,
    definitions: FxHashMap<SourceSpan, SourceSpan>,
    names: FxHashSet<SmolStr>,
    host_defaults: FxHashMap<SmolStr, SmolStr>,
    local_palettes: FxHashMap<(u32, SmolStr), Option<SmolStr>>,
    package_palettes: FxHashMap<(SmolStr, SmolStr), Option<SmolStr>>,
    #[cfg(feature = "source")]
    companions: CompanionPalettes,
}

#[cfg(feature = "source")]
#[derive(Debug, Default, Clone, PartialEq, Eq)]
struct CompanionPalettes {
    projections: FxHashMap<(SmolStr, SmolStr), PaletteChoice>,
    roles: FxHashMap<(SmolStr, SmolStr), PaletteChoice>,
    relative_roles: FxHashMap<SmolStr, PaletteChoice>,
}

#[cfg(feature = "source")]
#[derive(Debug, Clone, PartialEq, Eq)]
struct PaletteChoice {
    priority: PalettePriority,
    binding: PaletteBinding,
}

#[cfg(feature = "source")]
#[derive(Debug, Clone, PartialEq, Eq)]
enum PaletteBinding {
    Resolved { path: SmolStr, file: u32 },
    Ambiguous([u32; 2]),
}

#[cfg(feature = "source")]
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum PalettePriority {
    Theme,
    Module,
    Entry,
}

#[cfg(feature = "source")]
#[derive(Clone, Copy)]
struct CompanionImport<'a> {
    root: &'a str,
    priority: PalettePriority,
}

#[derive(Clone, Copy)]
struct Token<'a> {
    node: &'a BlueprintNode,
    theme: Option<&'a BlueprintNode>,
}

#[cfg(feature = "source")]
impl TokenLinks {
    pub(crate) fn link(source: &UiBlueprint) -> Parsed<Self> {
        let tokens = tokens(source).collect::<Vec<_>>();

        let mut links = Self::default();
        let entry_tokens: FxHashSet<_> = source
            .module_scope(0)
            .into_iter()
            .flat_map(|scope| {
                scope
                    .bindings(SymbolKind::Token)
                    .map(|(_, symbol)| symbol.span)
            })
            .collect();
        let mut canonical_count = FxHashMap::default();
        let mut entry_canonical_count = FxHashMap::default();
        for token in tokens.iter().filter(|token| token.is_module_definition()) {
            let name =
                SmolStr::from(source.qualified_token(token.node.span.file_id, &token.node.tag));
            *canonical_count.entry(name.clone()).or_insert(0usize) += 1;
            if entry_tokens.contains(&token.node.span) {
                *entry_canonical_count.entry(name).or_insert(0usize) += 1;
            }
        }
        let mut base_by_package: FxHashMap<(SmolStr, SmolStr), PaletteChoice> =
            FxHashMap::default();
        let companion_sources = companion_sources(source, tokens.iter().copied());
        let companion_imports = companion_imports(source, &companion_sources);
        for token in tokens.iter().filter(|token| token.is_module_definition()) {
            let node = token.node;
            let file = node.span.file_id;
            let canonical = SmolStr::from(source.qualified_token(file, &node.tag));
            let is_entry = entry_tokens.contains(&node.span);
            let path = if canonical_count[&canonical] == 1
                || (is_entry && entry_canonical_count.get(&canonical).copied() == Some(1))
            {
                canonical.clone()
            } else {
                token.internal_path(source)
            };
            links.register(source, token, path.clone())?;
            if token.theme.is_none() {
                if file == 0 {
                    links.host_defaults.insert(node.tag.clone(), path.clone());
                }
                if node.exported {
                    let priority = if is_entry
                        || companion_imports
                            .get(&file)
                            .is_some_and(|import| import.priority == PalettePriority::Entry)
                    {
                        PalettePriority::Entry
                    } else {
                        PalettePriority::Module
                    };
                    PaletteChoice::new(priority, path.clone(), file).insert(
                        &mut base_by_package,
                        palette_key(source, file, canonical.clone()),
                    );
                }
                if node.visibility() == Visibility::Public
                    && let Some(&import) = companion_imports.get(&file)
                {
                    links
                        .companions
                        .bind(import, file, canonical, &node.tag, path);
                }
            }
        }

        let mut entry_companions: FxHashMap<(SmolStr, SmolStr), Option<SmolStr>> =
            FxHashMap::default();
        for token in tokens
            .iter()
            .filter(|token| token.is_module_definition() && token.theme.is_none())
        {
            let node = token.node;
            let file = node.span.file_id;
            if node.visibility() == Visibility::Public
                && let Some(import) = companion_imports.get(&file)
                && import.priority == PalettePriority::Entry
                && let Some(path) = links.paths.get(&node.span)
            {
                let canonical = SmolStr::from(source.qualified_token(file, &node.tag));
                insert_unique(
                    &mut entry_companions,
                    (import.root.into(), canonical),
                    path.clone(),
                );
            }
        }
        for token in tokens
            .iter()
            .filter(|token| token.is_module_definition() && token.theme.is_none())
        {
            let node = token.node;
            let file = node.span.file_id;
            if node.visibility() == Visibility::Public
                && let Some(import) = companion_imports.get(&file)
                && import.priority == PalettePriority::Module
            {
                let canonical = SmolStr::from(source.qualified_token(file, &node.tag));
                let root = import.root;
                let winner = entry_companions
                    .get(&(root.into(), canonical.clone()))
                    .or_else(|| {
                        (!root.is_empty()).then(|| {
                            entry_companions.get(&(SmolStr::default(), canonical.clone()))
                        })?
                    })
                    .and_then(Option::as_ref);
                if let Some(winner) = winner {
                    links.paths.insert(node.span, winner.clone());
                    links.shadowed.insert(node.span);
                    let key = palette_key(source, file, canonical);
                    PaletteChoice::new(PalettePriority::Entry, winner.clone(), file)
                        .insert(&mut base_by_package, key);
                }
            }
        }

        let theme_palettes: FxHashSet<_> = tokens
            .iter()
            .filter_map(|token| {
                let theme = token.theme?;
                let file = token.node.span.file_id;
                (file != theme.span.file_id
                    && source.theme_token_visible(theme.span, token.node.span))
                .then(|| {
                    let dependency = &source.dependencies[file as usize];
                    (&dependency.uri, &dependency.namespace)
                })
            })
            .collect();
        // A palette imported as both a base sheet and a named layer shares its role paths.
        if let Some(entry) = source.module_scope(0) {
            for (_, symbol) in entry.bindings(SymbolKind::Token) {
                let file = symbol.span.file_id;
                let dependency = &source.dependencies[file as usize];
                if theme_palettes.contains(&(&dependency.uri, &dependency.namespace))
                    && symbol.visibility == Visibility::Public
                    && let Some(path) = links.paths.get(&symbol.span)
                {
                    let name = source.qualified_token(file, &symbol.name).into();
                    insert_unique(
                        &mut links.package_palettes,
                        palette_key(source, file, name),
                        path.clone(),
                    );
                }
            }
        }

        let mut projected_companions = FxHashMap::default();
        for token in &tokens {
            let Some(theme) = token.theme else { continue };
            let file = token.node.span.file_id;
            let dependency = &source.dependencies[file as usize];
            if file != theme.span.file_id
                && token.node.visibility() == Visibility::Public
                && let Some(&root) = companion_sources.get(&dependency.uri)
                && source.theme_token_visible(theme.span, token.node.span)
            {
                insert_unique(
                    &mut projected_companions,
                    SmolStr::from(source.qualified_token(file, &token.node.tag)),
                    root.into(),
                );
            }
        }

        let entry_themes: FxHashSet<_> = source
            .module_scope(0)
            .into_iter()
            .flat_map(|scope| {
                scope
                    .bindings(SymbolKind::Theme)
                    .map(|(_, symbol)| symbol.span)
            })
            .collect();
        for token in tokens
            .iter()
            .filter(|token| !token.is_module_definition() && !token.node.flag("@token-override"))
        {
            let Some(theme) = token.theme else { continue };
            let node = token.node;
            let file = node.span.file_id;
            let owner = theme.span.file_id;
            let dependency = &source.dependencies[file as usize];
            let canonical = SmolStr::from(source.qualified_token(file, &node.tag));
            let key = palette_key(source, file, canonical.clone());
            let approved = file == owner || source.theme_token_visible(theme.span, node.span);
            let path = if file == owner {
                let base = source
                    .module_scope(file)
                    .and_then(|scope| scope.resolve(SymbolKind::Token, &node.tag))
                    .and_then(|symbol| links.paths.get(&symbol.span));
                base.or_else(|| {
                    theme
                        .exported
                        .then(|| base_by_package.get(&key).and_then(PaletteChoice::path))
                        .flatten()
                })
                .cloned()
                .unwrap_or_else(|| {
                    format_smolstr!(
                        "$@palette:{:?}:{:?}::{}",
                        source.dependencies[file as usize].uri.as_str(),
                        source.namespace(file),
                        node.tag
                    )
                })
            } else if approved {
                base_by_package
                    .get(&key)
                    .and_then(PaletteChoice::path)
                    .cloned()
                    .or_else(|| {
                        let &root = companion_sources.get(&dependency.uri)?;
                        (!canonical_count.contains_key(&canonical)
                            && projected_companions.get(&canonical)?.as_deref() == Some(root))
                        .then_some(canonical)
                    })
                    .unwrap_or_else(|| format_smolstr!("$@palette:{:?}::{}", key.0, key.1))
            } else {
                token.internal_path(source)
            };
            links.register(source, token, path.clone())?;
            if approved {
                insert_unique(
                    &mut links.local_palettes,
                    (owner, local_palette_name(source, owner, file, &node.tag)),
                    path.clone(),
                );
                // A story can select a private theme in its own projection. Its
                // companion components use the public roles of that projected palette.
                let companion = node.visibility() == Visibility::Public
                    && companion_sources.contains_key(&dependency.uri)
                    && source.dependencies[owner as usize]
                        .projection
                        .imports
                        .iter()
                        .any(|edge| edge.target == file && allows_companion(edge));
                let entry_theme = entry_themes.contains(&theme.span);
                if file != owner && (companion || entry_theme) {
                    // Projected entry themes supply companion stories in the same
                    // projection, and unprojected themes also supply aliased components.
                    if companion && entry_theme {
                        let choice = PaletteChoice::new(PalettePriority::Theme, path.clone(), file);
                        choice.insert(&mut links.companions.projections, key.clone());
                        if dependency.namespace.is_empty() {
                            choice.insert(&mut links.companions.roles, key.clone());
                        }
                    }
                    insert_unique(&mut links.package_palettes, key, path);
                }
            }
        }

        let mut writes: FxHashMap<(Option<SourceSpan>, SourceSpan), Vec<SourceSpan>> =
            FxHashMap::default();
        for token in tokens
            .iter()
            .filter(|token| token.node.flag("@token-override"))
        {
            let node = token.node;
            let definition = override_target(source, node.span, &node.tag)?;
            links
                .override_targets
                .insert(node.require_arg(0)?.span, definition);
            writes
                .entry((token.theme.map(|theme| theme.span), definition))
                .or_default()
                .push(node.span);
        }
        for (_, mut overrides) in writes {
            overrides.sort_unstable_by_key(|&span| {
                (
                    source.import_dag.order(span.file_id),
                    source.namespace(span.file_id),
                    span.start,
                )
            });
            let mut winners: Vec<SourceSpan> = Vec::new();
            for span in overrides {
                if let Some(&previous) = winners
                    .iter()
                    .find(|previous| previous.file_id == span.file_id)
                {
                    return Err(conflict(
                        source,
                        span,
                        "duplicate token override in this scope".into(),
                        previous,
                        "other token override".into(),
                    ));
                }
                winners.retain(|previous| {
                    let shadowed = source.import_dag.depends_on(span.file_id, previous.file_id);
                    if shadowed {
                        links.shadowed.insert(*previous);
                    }
                    !shadowed
                });
                winners.push(span);
            }
            if let [left, right, ..] = winners.as_slice() {
                return Err(conflict(
                    source,
                    *right,
                    "ambiguous token overrides from incomparable modules".into(),
                    *left,
                    "other token override".into(),
                ));
            }
        }
        Ok(links)
    }

    fn register(&mut self, source: &UiBlueprint, token: &Token<'_>, path: SmolStr) -> Parsed<()> {
        let node = token.node;
        self.paths.insert(node.span, path);
        self.definitions
            .insert(node.require_arg(0)?.span, node.span);
        self.names.insert(node.tag.clone());
        self.names
            .insert(source.qualified_token(node.span.file_id, &node.tag).into());
        Ok(())
    }
}

fn tokens(source: &UiBlueprint) -> impl Iterator<Item = Token<'_>> {
    source.declarations.iter().flat_map(|node| {
        let (blocks, theme) = if node.tag == "theme" {
            (node.children.as_slice(), Some(node))
        } else {
            (std::slice::from_ref(node), None)
        };
        blocks
            .iter()
            .filter(|node| node.tag == "tokens")
            .flat_map(move |block| block.children.iter().map(move |node| Token { node, theme }))
    })
}

fn companion_sources<'a>(
    source: &'a UiBlueprint,
    tokens: impl Iterator<Item = Token<'a>>,
) -> FxHashMap<&'a AssetUri, &'a str> {
    // A file-form import in a theme declares a palette. The themes directory
    // also admits standalone token palettes used as package defaults.
    let mut declared = FxHashSet::default();
    for origin in &source.dependencies {
        if origin.projection.activation.is_some() {
            continue;
        }
        for edge in &origin.projection.imports {
            let dependency = &source.dependencies[edge.target as usize];
            if allows_companion(edge) && dependency.projection.activation.is_some() {
                declared.insert(&dependency.uri);
            }
        }
    }
    tokens
        .filter_map(|token| {
            let file = token.node.span.file_id;
            if token.node.visibility() != Visibility::Public
                || token.theme.is_some_and(|theme| theme.span.file_id == file)
            {
                return None;
            }
            let uri = &source.dependencies.get(file as usize)?.uri;
            let root = uri
                .companion_palette_directory_scope()
                .or_else(|| declared.contains(uri).then(|| uri.package_scope()))?;
            Some((uri, root))
        })
        .collect()
}

#[cfg(feature = "source")]
fn companion_imports<'a>(
    source: &UiBlueprint,
    palettes: &FxHashMap<&AssetUri, &'a str>,
) -> FxHashMap<u32, CompanionImport<'a>> {
    let mut imports = FxHashMap::<u32, CompanionImport<'_>>::default();
    for origin in &source.dependencies {
        for edge in &origin.projection.imports {
            let dependency = &source.dependencies[edge.target as usize];
            if dependency.projection.activation.is_none()
                && allows_companion(edge)
                && let Some(&root) = palettes.get(&dependency.uri)
            {
                let import = CompanionImport {
                    root,
                    priority: if origin.file_id == 0 {
                        PalettePriority::Entry
                    } else {
                        PalettePriority::Module
                    },
                };
                imports
                    .entry(edge.target)
                    .and_modify(|previous| {
                        if previous.priority < import.priority {
                            *previous = import;
                        }
                    })
                    .or_insert(import);
            }
        }
    }
    imports
}

fn allows_companion(edge: &ImportEdge) -> bool {
    edge.selection.is_none() && edge.visibility != Visibility::Package
}

impl AssetUri {
    /// Identifies conventional palette paths. A loaded module must also export tokens
    /// to supply a companion palette.
    pub fn companion_palette_directory_scope(&self) -> Option<&str> {
        let (directory, name) = self.as_str().rsplit_once('/')?;
        if !name.ends_with(".fret") {
            return None;
        }
        let root = if directory == "themes" {
            ""
        } else {
            directory.strip_suffix("/themes")?
        };
        let scope = self.package_scope();
        (root.len() >= scope.len()).then_some(if scope.is_empty() { root } else { scope })
    }
}

#[cfg(feature = "source")]
impl CompanionPalettes {
    fn has_conflicts(&self) -> bool {
        self.projections
            .values()
            .chain(self.roles.values())
            .chain(self.relative_roles.values())
            .any(|choice| choice.conflicting_files().is_some())
    }

    fn bind(
        &mut self,
        import: CompanionImport<'_>,
        file: u32,
        projected: SmolStr,
        role: &SmolStr,
        path: SmolStr,
    ) {
        let root = import.root;
        let mut choice = PaletteChoice::new(import.priority, path, file);
        let unaliased = projected == role.as_str();
        choice.insert(&mut self.projections, (root.into(), projected));
        choice.insert(&mut self.roles, (root.into(), role.clone()));
        if root.starts_with('@') {
            if !unaliased {
                choice.priority = PalettePriority::Module;
            }
            choice.insert(&mut self.relative_roles, role.clone());
        }
    }

    fn resolve(&self, uri: &AssetUri, projected: &str, role: &str) -> Option<&PaletteChoice> {
        if role.contains("::") {
            return None;
        }
        let lookup = |root: &str| {
            let projection = self.projections.get(&(root.into(), projected.into()));
            let default = self.roles.get(&(root.into(), role.into()));
            match (projection, default) {
                (Some(projection), Some(default)) if default.priority > projection.priority => {
                    Some(default)
                }
                (projection, default) => projection.or(default),
            }
        };
        let pick = |root: &str| {
            let primary = lookup(root);
            let entry_relative =
                lookup("").filter(|choice| choice.priority == PalettePriority::Entry);
            match (primary, entry_relative) {
                (Some(primary), Some(entry)) if entry.priority > primary.priority => Some(entry),
                (primary, entry) => primary.or(entry),
            }
        };
        match uri.package_id() {
            Some(package) => story_package_root(uri)
                .as_deref()
                .and_then(pick)
                .or_else(|| pick(package)),
            None if uri.scheme().is_none() => copied_package_root(uri.as_str())
                .as_deref()
                .and_then(pick)
                .or_else(|| {
                    std::iter::successors(Some(uri.as_str()), |path| {
                        (!path.is_empty()).then(|| path.rsplit_once('/').map_or("", |(dir, _)| dir))
                    })
                    .find_map(lookup)
                })
                .or_else(|| self.relative_roles.get(role)),
            None => lookup(uri.package_scope()),
        }
    }
}

#[cfg(feature = "source")]
impl PaletteChoice {
    fn new(priority: PalettePriority, path: SmolStr, file: u32) -> Self {
        Self {
            priority,
            binding: PaletteBinding::Resolved { path, file },
        }
    }

    fn path(&self) -> Option<&SmolStr> {
        match &self.binding {
            PaletteBinding::Resolved { path, .. } => Some(path),
            PaletteBinding::Ambiguous(_) => None,
        }
    }

    fn conflicting_files(&self) -> Option<[u32; 2]> {
        match self.binding {
            PaletteBinding::Ambiguous(files) => Some(files),
            PaletteBinding::Resolved { .. } => None,
        }
    }

    fn insert<K: Eq + std::hash::Hash>(&self, map: &mut FxHashMap<K, Self>, key: K) {
        map.entry(key)
            .and_modify(|existing| {
                if self.priority > existing.priority {
                    existing.clone_from(self);
                } else if self.priority == existing.priority
                    && let (
                        PaletteBinding::Resolved { path, file },
                        PaletteBinding::Resolved {
                            path: other_path,
                            file: other_file,
                        },
                    ) = (&existing.binding, &self.binding)
                    && path != other_path
                {
                    existing.binding = PaletteBinding::Ambiguous([*file, *other_file]);
                }
            })
            .or_insert_with(|| self.clone());
    }
}

#[cfg(feature = "source")]
fn companion_import_span(source: &UiBlueprint, file: u32) -> Option<SourceSpan> {
    // Entry imports take precedence; otherwise use the first edge that projects
    // the palette. For a theme, use the import authored in its owning block.
    let activation = source.dependencies[file as usize].projection.activation;
    source
        .dependencies
        .iter()
        .filter(|origin| activation.is_none_or(|theme| theme.file_id == origin.file_id))
        .flat_map(|origin| &origin.projection.imports)
        .find(|edge| edge.target == file && allows_companion(edge))
        .map(|edge| edge.directive)
}

#[cfg(feature = "source")]
impl Token<'_> {
    fn is_module_definition(&self) -> bool {
        !self.node.flag("@token-override")
            && self.theme.is_none_or(|theme| {
                self.node.span.file_id == theme.span.file_id && theme.exported && self.node.exported
            })
    }

    fn internal_path(&self, source: &UiBlueprint) -> SmolStr {
        let file = &source.dependencies[self.node.span.file_id as usize];
        let activation = self.theme.map(|theme| {
            let owner = &source.dependencies[theme.span.file_id as usize];
            (
                &owner.uri,
                &owner.namespace,
                theme.name().unwrap_or_default(),
            )
        });
        format_smolstr!(
            "$@module:{:?}:{:?}:{activation:?}::{}",
            file.uri.as_str(),
            file.namespace,
            self.node.tag
        )
    }
}

#[cfg(feature = "source")]
fn insert_unique<K: Eq + std::hash::Hash>(
    map: &mut FxHashMap<K, Option<SmolStr>>,
    key: K,
    path: SmolStr,
) {
    map.entry(key)
        .and_modify(|value| {
            if value.as_ref() != Some(&path) {
                *value = None;
            }
        })
        .or_insert(Some(path));
}

fn story_package_root(uri: &AssetUri) -> Option<SmolStr> {
    let organization = uri.package_id()?.strip_suffix("/stories")?;
    let (package, _) = uri.rel_path().split_once('/')?;
    Some(format_smolstr!("{organization}/{package}"))
}

fn copied_package_root(path: &str) -> Option<SmolStr> {
    if let Some((prefix, story)) = path
        .split_once("/stories/")
        .or_else(|| path.strip_prefix("stories/").map(|story| ("", story)))
    {
        Some(match story.split_once('/') {
            Some((package, _)) if prefix.is_empty() => package.into(),
            Some((package, _)) => format_smolstr!("{prefix}/{package}"),
            None => prefix.into(),
        })
    } else if let Some((prefix, _)) = path.split_once("/components/") {
        Some(SmolStr::from(prefix))
    } else {
        None
    }
}

fn palette_key(source: &UiBlueprint, file: u32, name: SmolStr) -> (SmolStr, SmolStr) {
    let uri = &source.dependencies[file as usize].uri;
    let scope = uri
        .companion_palette_directory_scope()
        .map(SmolStr::from)
        .or_else(|| story_package_root(uri))
        .or_else(|| {
            (uri.package_id().is_none() && uri.scheme().is_none())
                .then(|| copied_package_root(uri.as_str()))
                .flatten()
        })
        .unwrap_or_else(|| uri.package_scope().into());
    (scope, name)
}

#[cfg(feature = "source")]
fn local_palette_name(source: &UiBlueprint, owner: u32, file: u32, name: &str) -> SmolStr {
    let projected = source.namespace(file);
    let parent = source.namespace(owner);
    let alias = if parent.is_empty() {
        (!projected.is_empty()).then_some(projected)
    } else {
        projected
            .strip_prefix(parent)
            .and_then(|suffix| suffix.strip_prefix("::"))
    };
    super::prefixed_token(alias, name)
}

fn override_target(source: &UiBlueprint, span: SourceSpan, name: &str) -> Parsed<SourceSpan> {
    source
        .resolve_at(span, SymbolKind::Token, name)
        .filter(|symbol| symbol.visibility != Visibility::Private)
        .map(|symbol| symbol.span)
        .ok_or_else(|| invalid(span, format!("unknown or private token override `{name}`")))
}

impl UiBlueprint {
    /// Lists the physical palette modules and their scopes in the linked import graph.
    pub fn companion_palette_sources(&self) -> Vec<(&AssetUri, &str)> {
        let mut palettes: Vec<_> = companion_sources(self, tokens(self)).into_iter().collect();
        palettes.sort_unstable();
        palettes
    }

    #[cfg(feature = "source")]
    pub(in crate::asset) fn validate_companion_palettes(&self) -> Parsed<()> {
        if !self.token_links.companions.has_conflicts() {
            return Ok(());
        }

        // Different scopes may use separate palettes. Check for conflicts only
        // at token reads that need the companion fallback.
        let links = &self.token_links;
        let mut themes = FxHashMap::<SourceSpan, FxHashSet<&str>>::default();
        for Token { node, theme } in tokens(self) {
            let Some(theme) = theme else { continue };
            if links.shadowed.contains(&node.span) {
                continue;
            }
            let definition = node
                .args()
                .next()
                .and_then(|entry| links.override_targets.get(&entry.span))
                .unwrap_or(&node.span);
            if let Some(path) = links.paths.get(definition) {
                themes.entry(theme.span).or_default().insert(path.as_str());
            }
        }
        self.declarations
            .iter()
            .try_for_each(|node| self.validate_palette_reads(node, &FxHashSet::default(), &themes))
    }

    #[cfg(feature = "source")]
    fn validate_palette_reads<'a>(
        &self,
        node: &'a BlueprintNode,
        inherited: &FxHashSet<&'a str>,
        themes: &FxHashMap<SourceSpan, FxHashSet<&'a str>>,
    ) -> Parsed<()> {
        let mut lexical = Cow::Borrowed(inherited);
        if node.tag != "theme" {
            for block in node.children.iter().filter(|child| child.tag == "tokens") {
                lexical
                    .to_mut()
                    .extend(block.children.iter().map(|token| token.tag.as_str()));
            }
        }
        if let Some(entry) = node.prop("theme")
            && let PropExpr::Literal(value) = &entry.value
        {
            let names = value
                .as_list()
                .unwrap_or_else(|| std::slice::from_ref(value));
            let visible = names.iter().filter_map(|name| {
                let theme = self.resolve_at(entry.span, SymbolKind::Theme, name.as_str()?)?;
                themes.get(&theme.span)
            });
            for paths in visible {
                lexical.to_mut().extend(paths);
            }
        }
        for entry in node.entries.iter() {
            let check = |name: &str| {
                if !lexical.contains(name)
                    && let Some(error) = self.companion_palette_conflict(entry.span, name)
                {
                    return Err(error);
                }
                Ok(())
            };
            match &entry.value {
                PropExpr::Token(name) => check(name)?,
                #[cfg(feature = "source")]
                PropExpr::Expression(text) if text.contains("$(") => {
                    let block = entry.annotation.as_deref() == Some("@pure-block");
                    if let Ok((body, _)) = parse_body(text, block) {
                        for query in body.descendants() {
                            if let Ok(Some(name)) = query_path(&query) {
                                check(&name)?;
                            }
                        }
                    }
                }
                _ => {}
            }
        }
        node.children
            .iter()
            .try_for_each(|child| self.validate_palette_reads(child, &lexical, themes))
    }

    pub(crate) fn token_reference_at(&self, span: SourceSpan, name: &str) -> Option<&str> {
        let symbol = self.resolve_at(span, SymbolKind::Token, name)?;
        self.token_links
            .paths
            .get(&symbol.span)
            .map(SmolStr::as_str)
    }

    pub(crate) fn token_reference(&self, file: u32, name: &str) -> Option<Cow<'_, str>> {
        let symbol = self.module_scope(file)?.resolve(SymbolKind::Token, name)?;
        self.token_links
            .paths
            .get(&symbol.span)
            .map(|path| Cow::Borrowed(path.as_str()))
    }

    pub(crate) fn token_declaration_at<'a>(&self, span: SourceSpan, name: &'a str) -> Cow<'a, str> {
        self.token_links
            .paths
            .get(&span)
            .map(|path| Cow::Owned(path.to_string()))
            .unwrap_or_else(|| self.qualified_token(span.file_id, name))
    }

    pub(crate) fn token_override(&self, span: SourceSpan, name: &str) -> Parsed<Cow<'_, str>> {
        let target = override_target(self, span, name)?;
        self.token_links
            .paths
            .get(&target)
            .map(|path| Cow::Borrowed(path.as_str()))
            .ok_or_else(|| invalid(span, format!("unknown token override `{name}`")))
    }

    pub(crate) fn token_is_shadowed(&self, span: SourceSpan) -> bool {
        self.token_links.shadowed.contains(&span)
    }

    pub(crate) fn token_override_shadows(
        &self,
        override_value: SourceSpan,
        declaration_value: SourceSpan,
    ) -> bool {
        self.token_links
            .override_targets
            .get(&override_value)
            .is_some_and(|target| {
                self.token_links.definitions.get(&declaration_value) == Some(target)
            })
    }

    pub(crate) fn known_token(&self, name: &str) -> bool {
        self.token_links.names.contains(name)
            || name.rsplit_once("::").is_some_and(|(_, bare)| {
                self.token_links
                    .names
                    .contains(format_smolstr!("${bare}").as_str())
            })
    }

    pub(crate) fn has_linked_tokens(&self) -> bool {
        !self.token_links.names.is_empty()
    }

    pub(crate) fn host_palette_token(&self, span: SourceSpan, name: &str) -> Option<&str> {
        if is_system_token(name) {
            return None;
        }
        let file = span.file_id;
        let uri = &self.dependencies.get(file as usize)?.uri;
        let local = self
            .token_links
            .local_palettes
            .get(&(file, name.into()))
            .and_then(Option::as_ref);
        let projected = self.qualified_token(file, name);
        let palette = local.map(SmolStr::as_str).or_else(|| {
            if uri.package_id().is_none() && uri.scheme().is_none() {
                let projected: SmolStr = projected.as_ref().into();
                std::iter::successors(Some(uri.as_str()), |path| {
                    (!path.is_empty()).then(|| path.rsplit_once('/').map_or("", |(dir, _)| dir))
                })
                .find_map(|dir| {
                    self.token_links
                        .package_palettes
                        .get(&(dir.into(), projected.clone()))
                        .and_then(Option::as_ref)
                        .map(SmolStr::as_str)
                })
            } else {
                self.token_links
                    .package_palettes
                    .get(&palette_key(self, file, projected.as_ref().into()))
                    .and_then(Option::as_ref)
                    .map(SmolStr::as_str)
            }
        });
        #[cfg(feature = "source")]
        let palette = palette.or_else(|| {
            self.token_links
                .companions
                .resolve(uri, &projected, name)
                .and_then(PaletteChoice::path)
                .map(SmolStr::as_str)
        });
        palette.or_else(|| {
            self.token_links
                .host_defaults
                .get(name)
                .map(SmolStr::as_str)
        })
    }

    #[cfg(feature = "source")]
    fn companion_palette_conflict(&self, span: SourceSpan, name: &str) -> Option<BlueprintError> {
        let file = span.file_id;
        let uri = &self.dependencies.get(file as usize)?.uri;
        let projected = self.qualified_token(file, name);
        let [first, second] = self
            .token_links
            .companions
            .resolve(uri, &projected, name)?
            .conflicting_files()?;
        if self.token_reference_at(span, name).is_some()
            || self.host_palette_token(span, name).is_some()
        {
            return None;
        }
        Some(conflict(
            self,
            companion_import_span(self, second)?,
            format!("ambiguous companion palette for token `{name}`"),
            companion_import_span(self, first)?,
            format!("other companion palette import for token `{name}`"),
        ))
    }
}
