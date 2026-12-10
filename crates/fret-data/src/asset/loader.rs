use std::{cell::RefCell, fmt, sync::Arc};

use fret_compiler::{CompileOptions, PackageFs};
use fret_syntax::ParseLimits;
use rustc_hash::FxHashMap;

use super::{
    AssetDependency, AssetProvider, AssetStatus, AssetUri, ImportProjection, LoadOutcome,
    poll_asset,
};
use crate::SandboxPolicy;
use crate::blueprint::{
    BlueprintError, BlueprintNode, SourceSnapshot, SourceSpan, SourceStore, UiBlueprint, invalid,
    source_compile::{document_manifest, finish_compilation, source_metadata},
};
use crate::expr::LocalizationProfile;
use crate::patch::CustomTagSpec;
use crate::sandbox::intersect_parse_limits;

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
            for component in blueprint.declarations("component") {
                let name = component.name()?;
                if self.config.custom_tags.iter().any(|tag| tag.tag == name) {
                    return Err(blueprint.attach_error_source(invalid(
                        component.span,
                        format!("component `{name}` collides with a registered tag"),
                    )));
                }
            }
            self.config.apply_localization(blueprint);
            blueprint.load_config = Arc::new(self.clone());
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
struct SourcePolicies<'a> {
    initial: Option<&'a SandboxPolicy>,
    mount: Option<&'a SandboxPolicy>,
}

impl<'a> SourcePolicies<'a> {
    fn iter(self) -> impl Iterator<Item = &'a SandboxPolicy> {
        [self.initial, self.mount].into_iter().flatten()
    }

    fn check_asset(self, uri: &AssetUri, span: SourceSpan) -> Result<(), BlueprintError> {
        for policy in self.iter() {
            policy.check_asset(uri.as_str(), span)?;
        }
        Ok(())
    }
}

fn load(
    provider: &mut dyn AssetProvider,
    uri: &AssetUri,
    sources: &mut SourceStore,
    policies: SourcePolicies<'_>,
    limits: ParseLimits,
) -> Result<LoadOutcome, BlueprintError> {
    let roots = provider.package_roots().clone();
    let uri = roots
        .canonicalize(uri)
        .map_err(|error| invalid(SourceSpan::default(), format!("{uri}: {error}")))?;
    let relative = uri
        .scheme_path()
        .and_then(|path| path.split_once('/').map(|(_, relative)| relative))
        .or_else(|| uri.scheme_path())
        .unwrap_or_else(|| uri.rel_path());
    let prefix = &uri.as_str()[..uri.as_str().len() - relative.len()];
    let entry = format!("src/{relative}");
    sources.prune();
    let fs = ProviderPackage {
        prefix,
        manifest: document_manifest(&entry),
        policies,
        limits,
        state: RefCell::new(ProviderReads {
            provider,
            sources,
            files: FxHashMap::default(),
            ready: Vec::new(),
            pending: Vec::new(),
            error: None,
        }),
    };
    let output = fret_compiler::compile_package(&fs, "", None, &CompileOptions::default());
    let ProviderReads {
        files,
        ready,
        pending,
        error,
        ..
    } = fs.state.into_inner();
    let compilation = finish_compilation(output, |path| {
        let file = ready.get((*files.get(path)?)?)?;
        Some((file.dependency.file_id, &file.snapshot))
    });
    if let Some(mut error) = error {
        if error.diagnostics.is_empty()
            && let Err(compiler_error) = compilation
            && let Some(mut import) = compiler_error.diagnostics.into_iter().next()
        {
            error.span = import.span;
            import.message.clone_from(&error.message);
            error.diagnostics.push(import);
        }
        return Err(error);
    }
    if !pending.is_empty() {
        return Ok(LoadOutcome::Pending {
            uris: pending,
            dependencies: ready.into_iter().map(|file| file.dependency).collect(),
        });
    }
    let mut compilation = compilation?;
    let mut blueprint = UiBlueprint {
        package_roots: roots,
        ..UiBlueprint::default()
    };
    for file in ready {
        blueprint.dependencies.push(file.dependency);
        blueprint.source_snapshots.push(file.snapshot);
        blueprint.declarations.extend(file.declarations);
    }
    compilation.declarations = blueprint.declarations.as_slice().into();
    blueprint.compilation = Some(Arc::new(compilation));
    Ok(LoadOutcome::Ready(blueprint))
}

struct ProviderPackage<'a, 'policy> {
    prefix: &'a str,
    manifest: String,
    policies: SourcePolicies<'policy>,
    limits: ParseLimits,
    state: RefCell<ProviderReads<'a>>,
}

struct ProviderReads<'a> {
    provider: &'a mut dyn AssetProvider,
    sources: &'a mut SourceStore,
    files: FxHashMap<String, Option<usize>>,
    ready: Vec<ReadySource>,
    pending: Vec<AssetUri>,
    error: Option<BlueprintError>,
}

struct ReadySource {
    dependency: AssetDependency,
    snapshot: Arc<SourceSnapshot>,
    declarations: Vec<BlueprintNode>,
}

impl PackageFs for ProviderPackage<'_, '_> {
    fn list_dir(&self, dir: &str) -> Option<Vec<String>> {
        dir.is_empty().then(|| {
            vec![
                fret_compiler::MANIFEST_FILENAME.to_owned(),
                "src".to_owned(),
            ]
        })
    }

    fn read_bytes(&self, path: &str) -> Option<Vec<u8>> {
        if path == fret_compiler::MANIFEST_FILENAME {
            return Some(self.manifest.as_bytes().to_vec());
        }
        let name = path.strip_prefix("src/")?.strip_suffix(".fret")?;
        let mut state = self.state.borrow_mut();
        if let Some(index) = state.files.get(path) {
            return Some(state.ready.get((*index)?)?.snapshot.bytes().to_vec());
        }
        if state.error.is_some() {
            return None;
        }
        let result = self.read_source(&mut state, name);
        let index = match result {
            Ok(index) => index,
            Err(error) => {
                state.error = Some(error);
                None
            }
        };
        state.files.insert(path.to_owned(), index);
        Some(state.ready.get(index?)?.snapshot.bytes().to_vec())
    }
}

impl ProviderPackage<'_, '_> {
    fn read_source(
        &self,
        state: &mut ProviderReads<'_>,
        name: &str,
    ) -> Result<Option<usize>, BlueprintError> {
        const MAX_SOURCE_FILES: usize = 256;
        let span = SourceSpan::default();
        if state.files.len() >= MAX_SOURCE_FILES {
            return Err(invalid(span, "source file limit exceeded"));
        }
        let uri = state
            .provider
            .package_roots()
            .resolve(&format!("{}{name}.fret", self.prefix))
            .map_err(|error| invalid(span, error.to_string()))?;
        self.policies.check_asset(&uri, span)?;
        match poll_asset(state.provider, &uri) {
            AssetStatus::Ready { bytes, rev } => {
                let index = state.ready.len();
                let file_id = index as u32;
                let snapshot = state.sources.retain_revision(&uri, rev, bytes);
                let declarations = source_metadata(&snapshot, file_id, self.limits)?;
                state.ready.push(ReadySource {
                    dependency: AssetDependency {
                        uri,
                        rev,
                        file_id,
                        namespace: Default::default(),
                        projection: ImportProjection {
                            activation: None,
                            imports: Vec::new(),
                        },
                    },
                    snapshot,
                    declarations,
                });
                Ok(Some(index))
            }
            AssetStatus::Pending => {
                state.pending.push(uri);
                Ok(None)
            }
            AssetStatus::NotFound => {
                Err(invalid(span, format!("source module `{uri}` is missing")))
            }
            AssetStatus::Error(message) => Err(invalid(span, format!("{uri}: {message}"))),
        }
    }
}
