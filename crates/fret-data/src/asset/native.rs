use std::{collections::hash_map::Entry, sync::Arc};

use fret_syntax::ParseLimits;
use rustc_hash::{FxHashMap, FxHashSet};
use smol_str::{SmolStr, format_smolstr};

use super::{AssetProvider, AssetUri, LoadOutcome, load, visibility::Scopes};
use crate::SandboxPolicy;
use crate::blueprint::{
    BlueprintError, BlueprintNode, Diagnostic, SourceSnapshot, SourceSpan, SourceStore,
    UiBlueprint, invalid,
};
use crate::expr::NativeLocalization;
use crate::patch::CustomTagSpec;
use crate::sandbox::intersect_parse_limits;
use crate::schema::builtin_tag;

/// Loads a Native blueprint from the provider, or reports its pending source assets.
pub fn load_native_blueprint(
    provider: &mut dyn AssetProvider,
    uri: &AssetUri,
) -> Result<LoadOutcome, BlueprintError> {
    load_native_blueprint_with_sources(provider, uri, &mut SourceStore::default())
}

/// Loads a Native blueprint and reuses live source snapshots for unchanged revisions.
pub fn load_native_blueprint_with_sources(
    provider: &mut dyn AssetProvider,
    uri: &AssetUri,
    sources: &mut SourceStore,
) -> Result<LoadOutcome, BlueprintError> {
    AssetLoader::new(provider, sources).load_native(uri)
}

/// Loads a Native blueprint after authorizing every source URI before fetching it.
pub fn load_native_blueprint_with_policy(
    provider: &mut dyn AssetProvider,
    uri: &AssetUri,
    policy: &SandboxPolicy,
) -> Result<LoadOutcome, BlueprintError> {
    load_native_blueprint_with_sources_and_policy(
        provider,
        uri,
        &mut SourceStore::default(),
        policy,
    )
}

/// Loads a Native blueprint with asset grants and a reusable source snapshot store.
pub fn load_native_blueprint_with_sources_and_policy(
    provider: &mut dyn AssetProvider,
    uri: &AssetUri,
    sources: &mut SourceStore,
    policy: &SandboxPolicy,
) -> Result<LoadOutcome, BlueprintError> {
    AssetLoader::new(provider, sources)
        .with_policy(policy)
        .load_native(uri)
}

/// Configures strict Native loading against an injected asset provider and revision store.
pub struct AssetLoader<'a> {
    provider: &'a mut dyn AssetProvider,
    sources: &'a mut SourceStore,
    policy: Option<&'a SandboxPolicy>,
    config: Config<'a>,
    localization: FxHashMap<AssetUri, Arc<NativeLocalization>>,
    strict_catalogs: bool,
}

#[derive(Clone, Copy, Default)]
pub(super) struct Config<'a> {
    pub(super) limits: ParseLimits,
    pub(super) custom_tags: &'a [CustomTagSpec],
}

impl<'a> AssetLoader<'a> {
    pub fn new(provider: &'a mut dyn AssetProvider, sources: &'a mut SourceStore) -> Self {
        Self {
            provider,
            sources,
            policy: None,
            config: Config::default(),
            localization: FxHashMap::default(),
            strict_catalogs: false,
        }
    }

    /// Sets the source parser limits for each physical document, including imports.
    pub fn with_parse_limits(mut self, limits: ParseLimits) -> Self {
        self.config.limits = limits;
        self
    }

    /// Checks visible template names against the supplied registration catalog.
    pub fn with_custom_tags(mut self, custom_tags: &'a [CustomTagSpec]) -> Self {
        self.config.custom_tags = custom_tags;
        self
    }

    /// Applies a localization profile to every projection of the canonical source URI.
    pub fn with_module_localization(mut self, uri: AssetUri, profile: NativeLocalization) -> Self {
        self.localization.insert(uri, Arc::new(profile));
        self
    }

    /// Requires pinned catalog verification for every localization call in the loaded graph.
    pub fn with_strict_catalogs(mut self) -> Self {
        self.strict_catalogs = true;
        self
    }

    /// Authorizes source URIs and intersects the loader's limits with the sandbox parser profile.
    pub fn with_policy(mut self, policy: &'a SandboxPolicy) -> Self {
        self.policy = Some(policy);
        self
    }

    /// Resolves a Native import graph from the entry URI in authored order.
    pub fn load_native(&mut self, uri: &AssetUri) -> Result<LoadOutcome, BlueprintError> {
        let mut config = self.config;
        if let Some(policy) = self.policy {
            config.limits = intersect_parse_limits(config.limits, policy.native_parse_limits());
        }
        let mut outcome = load(self.provider, uri, self.sources, self.policy, Some(config))?;
        if let LoadOutcome::Ready(blueprint) = &mut outcome {
            let strict = self.strict_catalogs.then(|| {
                Arc::new(NativeLocalization {
                    strict: true,
                    ..NativeLocalization::default()
                })
            });
            blueprint
                .native_localization
                .extend(blueprint.dependencies.iter().filter_map(|dep| {
                    let profile = match self.localization.get(&dep.uri) {
                        Some(profile) if self.strict_catalogs && !profile.strict => {
                            Arc::new(NativeLocalization {
                                strict: true,
                                ..profile.as_ref().clone()
                            })
                        }
                        Some(profile) => Arc::clone(profile),
                        None => Arc::clone(strict.as_ref()?),
                    };
                    Some((dep.file_id, profile))
                }));
        }
        Ok(outcome)
    }
}

impl std::fmt::Debug for AssetLoader<'_> {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("AssetLoader")
            .field("parse_limits", &self.config.limits)
            .field("custom_tag_count", &self.config.custom_tags.len())
            .field("has_policy", &self.policy.is_some())
            .field("localization_profile_count", &self.localization.len())
            .field("strict_catalogs", &self.strict_catalogs)
            .finish_non_exhaustive()
    }
}

pub(super) fn parse(
    text: &str,
    file_id: u32,
    source: &Arc<SourceSnapshot>,
    limits: ParseLimits,
) -> Result<UiBlueprint, BlueprintError> {
    crate::native::parse_document_with_limits(text, file_id, limits).map_err(|mut error| {
        if error.diagnostics.is_empty() {
            return error.with_source(Arc::clone(source));
        }
        error.diagnostics = error
            .diagnostics
            .into_iter()
            .map(|diagnostic| {
                Diagnostic::new(
                    Arc::clone(source),
                    diagnostic.span,
                    diagnostic.message,
                    diagnostic.suggestion,
                )
            })
            .collect();
        error
    })
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum SymbolKind {
    Template,
    Type,
    Theme,
    Keyframes,
    Token,
}

impl SymbolKind {
    fn name(self) -> &'static str {
        match self {
            Self::Template => "template",
            Self::Type => "type",
            Self::Theme => "theme",
            Self::Keyframes => "keyframes",
            Self::Token => "token",
        }
    }
}

struct Symbol<'a> {
    kind: SymbolKind,
    name: &'a str,
    node: &'a BlueprintNode,
    exported: bool,
}

fn symbols<'a>(node: &'a BlueprintNode, out: &mut Vec<Symbol<'a>>) -> Result<(), BlueprintError> {
    let kind = match node.tag.as_str() {
        "template" => SymbolKind::Template,
        "@enum" | "@struct" => SymbolKind::Type,
        "theme" => SymbolKind::Theme,
        "keyframes" => SymbolKind::Keyframes,
        "layer" => {
            for child in &node.children {
                symbols(child, out)?;
            }
            return Ok(());
        }
        "tokens" => {
            out.extend(node.children.iter().map(|child| Symbol {
                kind: SymbolKind::Token,
                name: child.tag.strip_prefix('$').unwrap_or(&child.tag),
                node: child,
                exported: node.exported || child.exported,
            }));
            return Ok(());
        }
        _ => return Ok(()),
    };
    out.push(Symbol {
        kind,
        name: node.name()?,
        node,
        exported: node.exported,
    });
    Ok(())
}

pub(super) fn validate_scopes(
    blueprint: &UiBlueprint,
    custom_tags: &[CustomTagSpec],
) -> Result<(), BlueprintError> {
    let dependencies = &blueprint.dependencies;
    let scopes = Scopes(dependencies);
    validate_library_layers(blueprint, &scopes)?;
    let mut by_file: Vec<_> = dependencies.iter().map(|_| Vec::new()).collect();
    let mut themes = Vec::new();
    for node in &blueprint.declarations {
        symbols(node, &mut by_file[node.span.file_id as usize])
            .map_err(|error| blueprint.attach_error_source(error))?;
        if node.tag == "theme" {
            let mut local = Vec::new();
            for child in &node.children {
                let owner = if child.span.file_id == node.span.file_id {
                    &mut local
                } else {
                    &mut by_file[child.span.file_id as usize]
                };
                symbols(child, owner).map_err(|error| blueprint.attach_error_source(error))?;
            }
            themes.push((node.span, local));
        }
    }

    let mut visible = FxHashMap::<(SymbolKind, SmolStr), &Symbol<'_>>::default();
    let mut aliases = FxHashMap::default();
    let file_scopes = dependencies
        .iter()
        .zip(&by_file)
        .map(|(dep, symbols)| (dep.file_id, scopes.activation(dep.file_id), symbols));
    let theme_scopes = themes
        .iter()
        .map(|(theme, symbols)| (theme.file_id, Some(*theme), symbols));
    for (root, activation, local) in file_scopes.chain(theme_scopes) {
        visible.clear();
        aliases.clear();
        let scope = blueprint.namespace(root);
        let imports = scopes.files(root, activation, true);
        let files = || std::iter::once(root).chain(imports.iter().copied());
        for file in files() {
            let namespace = blueprint.namespace(file);
            let suffix = relative_namespace(namespace, scope);
            let symbols = if file == root {
                local
            } else {
                &by_file[file as usize]
            };
            for symbol in symbols.iter().filter(|item| file == root || item.exported) {
                let name = if suffix.is_empty() {
                    SmolStr::new(symbol.name)
                } else {
                    format_smolstr!("{suffix}::{}", symbol.name)
                };
                if symbol.kind == SymbolKind::Template
                    && (builtin_tag(&name).is_some()
                        || matches!(name.as_str(), "row" | "col" | "grid" | "spacer")
                        || custom_tags.iter().any(|tag| tag.tag == name.as_str()))
                {
                    return Err(blueprint.attach_error_source(invalid(
                        symbol.node.span,
                        format!("template `{name}` collides with a registered tag"),
                    )));
                }
                match visible.entry((symbol.kind, name)) {
                    Entry::Occupied(entry) => {
                        let kind = symbol.kind.name();
                        let name = &entry.key().1;
                        let message = if entry.get().node.span.file_id == symbol.node.span.file_id {
                            format!("duplicate {kind} `{name}`")
                        } else {
                            format!("ambiguous imported {kind} `{name}`")
                        };
                        return Err(conflict(
                            blueprint,
                            symbol.node.span,
                            message,
                            entry.get().node.span,
                            format!("other declaration of {kind} `{name}`"),
                        ));
                    }
                    Entry::Vacant(entry) => {
                        entry.insert(symbol);
                    }
                }
            }
        }
        for file in files() {
            for edge in scopes
                .edges(file, activation, file == root)
                .filter(|edge| edge.alias.is_some())
            {
                let name = relative_namespace(blueprint.namespace(edge.target), scope);
                match aliases.entry(name) {
                    Entry::Occupied(entry) => {
                        let &(target, previous) = entry.get();
                        if target != edge.target {
                            return Err(conflict(
                                blueprint,
                                edge.directive,
                                format!("ambiguous import alias `{name}`"),
                                previous,
                                format!("other import of alias `{name}`"),
                            ));
                        }
                    }
                    Entry::Vacant(entry) => {
                        entry.insert((edge.target, edge.directive));
                    }
                }
            }
        }
    }
    Ok(())
}

fn relative_namespace<'a>(namespace: &'a str, scope: &str) -> &'a str {
    if namespace == scope {
        ""
    } else if scope.is_empty() {
        namespace
    } else {
        namespace
            .strip_prefix(scope)
            .and_then(|suffix| suffix.strip_prefix("::"))
            .unwrap_or(namespace)
    }
}

fn conflict(
    blueprint: &UiBlueprint,
    span: SourceSpan,
    message: String,
    previous: SourceSpan,
    previous_message: String,
) -> BlueprintError {
    let mut error = blueprint.attach_error_source(invalid(span, message));
    if let Some(source) = blueprint.source_snapshots.get(previous.file_id as usize) {
        error.diagnostics.push(Diagnostic::new(
            Arc::clone(source),
            previous,
            previous_message,
            None,
        ));
    }
    error
}

fn validate_library_layers(
    blueprint: &UiBlueprint,
    scopes: &Scopes<'_>,
) -> Result<(), BlueprintError> {
    let libraries: Vec<_> = blueprint
        .dependencies
        .iter()
        .map(|file| {
            file.uri
                .package_id()
                .is_some_and(|package| blueprint.package_roots.is_library(package))
        })
        .collect();
    if !libraries.contains(&true) {
        return Ok(());
    }

    let mut public_overrides = vec![None; libraries.len()];
    let error = |span| {
        blueprint.attach_error_source(invalid(
            span,
            "library packages cannot export styles in the `overrides` layer",
        ))
    };
    for node in &blueprint.declarations {
        let owner = node.span.file_id as usize;
        let is_theme = node.tag == "theme";
        let theme_imports = (is_theme && node.exported).then(|| {
            scopes
                .files(node.span.file_id, Some(node.span), true)
                .into_iter()
                .collect::<FxHashSet<_>>()
        });
        let rules = if is_theme {
            &node.children
        } else {
            std::slice::from_ref(node)
        };
        for rule in rules
            .iter()
            .filter(|rule| rule.tag == "style" && rule.text("layer") == Some("overrides"))
        {
            let definition = rule.span.file_id as usize;
            let exposed = if is_theme {
                node.exported
                    && (definition == owner
                        || rule.exported
                            && theme_imports
                                .as_ref()
                                .is_some_and(|imports| imports.contains(&rule.span.file_id)))
            } else {
                rule.exported
            };
            if (libraries[definition] && rule.exported) || (libraries[owner] && exposed) {
                return Err(error(rule.span));
            }
            if exposed {
                public_overrides[owner].get_or_insert(rule.span);
            }
        }
    }
    for file in blueprint
        .dependencies
        .iter()
        .filter(|file| libraries[file.file_id as usize])
    {
        let imports = scopes.files(file.file_id, scopes.activation(file.file_id), false);
        if let Some(span) = imports
            .into_iter()
            .find_map(|id| public_overrides[id as usize])
        {
            return Err(error(span));
        }
    }
    Ok(())
}
