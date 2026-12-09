use std::{fmt, sync::Arc};

use fret_syntax::ParseLimits;
use rustc_hash::FxHashMap;

use super::{AssetProvider, AssetUri, LoadOutcome, load, visibility::SymbolKind};
use crate::SandboxPolicy;
use crate::blueprint::{
    BlueprintError, BlueprintNode, SourceSpan, SourceStore, UiBlueprint, invalid,
};
use crate::expr::LocalizationProfile;
use crate::patch::CustomTagSpec;
use crate::sandbox::intersect_parse_limits;
use crate::schema::builtin_tag;

/// Reusable options for loading a source graph and its subsequent revisions.
#[derive(Clone, Default)]
pub struct AssetLoaderConfig {
    limits: ParseLimits,
    custom_tags: Arc<[CustomTagSpec]>,
    localization: Option<Arc<FxHashMap<AssetUri, Arc<LocalizationProfile>>>>,
    strict_catalogs: bool,
}

impl AssetLoaderConfig {
    /// Sets the source parser limits for each physical document, including imports.
    pub fn with_parse_limits(mut self, limits: ParseLimits) -> Self {
        self.limits = limits;
        self
    }

    /// Checks visible template names against the supplied registration catalog.
    pub fn with_custom_tags(mut self, custom_tags: &[CustomTagSpec]) -> Self {
        self.custom_tags = Arc::from(custom_tags);
        self
    }

    /// Applies a localization profile to every projection of the canonical source URI.
    pub fn with_module_localization(mut self, uri: AssetUri, profile: LocalizationProfile) -> Self {
        let profiles = self.localization.get_or_insert_with(Arc::default);
        Arc::make_mut(profiles).insert(uri, Arc::new(profile));
        self
    }

    /// Requires pinned catalog verification for every localization call in the loaded graph.
    pub fn with_strict_catalogs(mut self) -> Self {
        self.strict_catalogs = true;
        self
    }

    fn apply_localization(&self, blueprint: &mut UiBlueprint) {
        let strict = self.strict_catalogs.then(|| {
            Arc::new(LocalizationProfile {
                strict: true,
                ..LocalizationProfile::default()
            })
        });
        blueprint
            .localization
            .extend(blueprint.dependencies.iter().filter_map(|dep| {
                let profile = self
                    .localization
                    .as_ref()
                    .and_then(|profiles| profiles.get(&dep.uri));
                let profile = match profile {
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
}

impl fmt::Debug for AssetLoaderConfig {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AssetLoaderConfig")
            .field("parse_limits", &self.limits)
            .field("custom_tag_count", &self.custom_tags.len())
            .field(
                "localization_profile_count",
                &self
                    .localization
                    .as_ref()
                    .map_or(0, |profiles| profiles.len()),
            )
            .field("strict_catalogs", &self.strict_catalogs)
            .finish_non_exhaustive()
    }
}

/// Configures strict source loading against an injected asset provider and revision store.
pub struct AssetLoader<'a> {
    provider: &'a mut dyn AssetProvider,
    sources: &'a mut SourceStore,
    provenance: LoadProvenance,
}

impl<'a> AssetLoader<'a> {
    /// Creates a loader over an injected provider and source snapshot cache.
    pub fn new(provider: &'a mut dyn AssetProvider, sources: &'a mut SourceStore) -> Self {
        Self {
            provider,
            sources,
            provenance: LoadProvenance::default(),
        }
    }

    /// Sets reusable source options for this load and the resulting blueprint's reloads.
    pub fn with_config(mut self, config: AssetLoaderConfig) -> Self {
        self.provenance.config = config;
        self
    }

    /// Sets the source parser limits for each physical document, including imports.
    pub fn with_parse_limits(mut self, limits: ParseLimits) -> Self {
        self.provenance.config = self.provenance.config.with_parse_limits(limits);
        self
    }

    /// Checks visible template names against the supplied registration catalog.
    pub fn with_custom_tags(mut self, custom_tags: &[CustomTagSpec]) -> Self {
        self.provenance.config = self.provenance.config.with_custom_tags(custom_tags);
        self
    }

    /// Applies a localization profile to every projection of the canonical source URI.
    pub fn with_module_localization(mut self, uri: AssetUri, profile: LocalizationProfile) -> Self {
        self.provenance.config = self
            .provenance
            .config
            .with_module_localization(uri, profile);
        self
    }

    /// Requires pinned catalog verification for every localization call in the loaded graph.
    pub fn with_strict_catalogs(mut self) -> Self {
        self.provenance.config = self.provenance.config.with_strict_catalogs();
        self
    }

    /// Authorizes source URIs and intersects the loader's limits with the sandbox parser profile.
    pub fn with_policy(mut self, policy: &SandboxPolicy) -> Self {
        self.provenance.policy = Some(Arc::new(policy.clone()));
        self
    }

    /// Resolves the import graph from the entry URI in authored order.
    pub fn load(&mut self, uri: &AssetUri) -> Result<LoadOutcome, BlueprintError> {
        self.provenance.load(self.provider, uri, self.sources, None)
    }
}

impl fmt::Debug for AssetLoader<'_> {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("AssetLoader")
            .field("provenance", &self.provenance)
            .finish_non_exhaustive()
    }
}

#[derive(Clone, Default)]
pub(crate) struct LoadProvenance {
    pub(crate) config: AssetLoaderConfig,
    policy: Option<Arc<SandboxPolicy>>,
}

impl LoadProvenance {
    pub(crate) fn load(
        &self,
        provider: &mut dyn AssetProvider,
        uri: &AssetUri,
        sources: &mut SourceStore,
        mount_policy: Option<&SandboxPolicy>,
    ) -> Result<LoadOutcome, BlueprintError> {
        let policies = SourcePolicies {
            initial: self.policy.as_deref(),
            mount: mount_policy,
        };
        let limits = policies.iter().fold(self.config.limits, |limits, policy| {
            intersect_parse_limits(limits, policy.parse_limits())
        });
        let mut outcome = load(provider, uri, sources, policies, limits)?;
        if let LoadOutcome::Ready(blueprint) = &mut outcome {
            validate_scopes(blueprint, &self.config.custom_tags)?;
            self.config.apply_localization(blueprint);
            blueprint.load_config = self.clone();
        }
        Ok(outcome)
    }
}

impl fmt::Debug for LoadProvenance {
    fn fmt(&self, formatter: &mut fmt::Formatter<'_>) -> fmt::Result {
        formatter
            .debug_struct("LoadProvenance")
            .field("config", &self.config)
            .field("has_policy", &self.policy.is_some())
            .finish_non_exhaustive()
    }
}

impl PartialEq for LoadProvenance {
    fn eq(&self, _other: &Self) -> bool {
        // Authored blueprint equality compares the loaded content and projections.
        true
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct SourcePolicies<'a> {
    initial: Option<&'a SandboxPolicy>,
    mount: Option<&'a SandboxPolicy>,
}

impl<'a> SourcePolicies<'a> {
    fn iter(self) -> impl Iterator<Item = &'a SandboxPolicy> {
        [self.initial, self.mount].into_iter().flatten()
    }

    pub(super) fn check_asset(
        self,
        uri: &AssetUri,
        span: SourceSpan,
    ) -> Result<(), BlueprintError> {
        for policy in self.iter() {
            policy.check_asset(uri.as_str(), span)?;
        }
        Ok(())
    }
}

fn validate_scopes(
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
