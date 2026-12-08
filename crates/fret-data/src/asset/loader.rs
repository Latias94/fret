use std::sync::Arc;

use fret_syntax::ParseLimits;
use rustc_hash::FxHashMap;

use super::{AssetProvider, AssetUri, LoadOutcome, load, visibility::SymbolKind};
use crate::SandboxPolicy;
use crate::blueprint::{
    BlueprintError, BlueprintNode, Diagnostic, SourceSpan, SourceStore, UiBlueprint, invalid,
};
use crate::expr::LocalizationProfile;
use crate::patch::CustomTagSpec;
use crate::sandbox::intersect_parse_limits;
use crate::schema::builtin_tag;

/// Configures strict source loading against an injected asset provider and revision store.
pub struct AssetLoader<'a> {
    provider: &'a mut dyn AssetProvider,
    sources: &'a mut SourceStore,
    policy: Option<&'a SandboxPolicy>,
    config: Config<'a>,
    localization: FxHashMap<AssetUri, Arc<LocalizationProfile>>,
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
    pub fn with_module_localization(mut self, uri: AssetUri, profile: LocalizationProfile) -> Self {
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

    /// Resolves the import graph from the entry URI in authored order.
    pub fn load(&mut self, uri: &AssetUri) -> Result<LoadOutcome, BlueprintError> {
        let mut config = self.config;
        if let Some(policy) = self.policy {
            config.limits = intersect_parse_limits(config.limits, policy.parse_limits());
        }
        let mut outcome = load(self.provider, uri, self.sources, self.policy, config)?;
        if let LoadOutcome::Ready(blueprint) = &mut outcome {
            let strict = self.strict_catalogs.then(|| {
                Arc::new(LocalizationProfile {
                    strict: true,
                    ..LocalizationProfile::default()
                })
            });
            blueprint
                .localization
                .extend(blueprint.dependencies.iter().filter_map(|dep| {
                    let profile = match self.localization.get(&dep.uri) {
                        Some(profile) if self.strict_catalogs && !profile.strict => {
                            Arc::new(LocalizationProfile {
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

pub(super) fn validate_scopes(
    blueprint: &UiBlueprint,
    custom_tags: &[CustomTagSpec],
) -> Result<(), BlueprintError> {
    validate_library_layers(blueprint)?;
    for scope in &*blueprint.module_scopes {
        for (name, symbol) in scope.bindings(SymbolKind::Template) {
            if builtin_tag(name).is_some()
                || matches!(name.as_str(), "row" | "col" | "grid" | "spacer")
                || custom_tags.iter().any(|tag| tag.tag == name.as_str())
            {
                return Err(blueprint.attach_error_source(invalid(
                    symbol.span,
                    format!("template `{name}` collides with a registered tag"),
                )));
            }
        }
    }
    Ok(())
}

pub(super) fn conflict(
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

fn validate_library_layers(blueprint: &UiBlueprint) -> Result<(), BlueprintError> {
    let libraries = blueprint
        .dependencies
        .iter()
        .filter(|file| {
            file.uri
                .package_id()
                .is_some_and(|package| blueprint.package_roots.is_library(package))
        })
        .collect::<Vec<_>>();
    if libraries.is_empty() {
        return Ok(());
    }

    let mut overrides = vec![Vec::new(); blueprint.dependencies.len()];
    let mut themes = FxHashMap::default();
    for node in &blueprint.declarations {
        if node.tag == "theme" {
            if let Some(rule) = node.children.iter().find_map(first_override) {
                themes.insert(node.span, rule.span);
            }
        } else if let Some(rule) = first_override(node) {
            overrides[rule.span.file_id as usize].push(rule);
        }
    }
    for file in libraries {
        let Some(scope) = blueprint.module_scope(file.file_id) else {
            continue;
        };
        let sheet_rule = scope
            .exported_sheet_owners()
            .flat_map(|owner| overrides[owner as usize].iter())
            .find(|rule| scope.exports_rule(rule.span.file_id, rule.visibility()))
            .map(|rule| rule.span);
        let theme_rule = scope
            .exported_themes()
            .find_map(|theme| themes.get(&theme).copied());
        if let Some(span) = sheet_rule.or(theme_rule) {
            return Err(blueprint.attach_error_source(invalid(
                span,
                "library packages cannot export styles in the `overrides` layer",
            )));
        }
    }
    Ok(())
}

fn first_override(node: &BlueprintNode) -> Option<&BlueprintNode> {
    match node.tag.as_str() {
        "style" if node.text("layer") == Some("overrides") => Some(node),
        "layer" => node.children.iter().find_map(first_override),
        _ => None,
    }
}
