use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Arc,
};

use fret_core::{NodeId, UiTree};
use fret_data::{
    DataStore, SourceSnapshot,
    patch::{CompiledModule, GpuAdmissionBudget, MountedBlueprint, patch_blueprint},
};
use serde::Serialize;

use super::{PatchError, PatchPlan, PatchSnapshot, load_candidate};

pub use fret_data::patch::{
    CascadeTier, ReloadDecision, ReloadEvidence, ReloadResetReason, ReloadResources, ReloadSurvivor,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Change<T> {
    pub before: T,
    pub after: T,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CascadeRule {
    pub property: String,
    pub selector: Option<String>,
    pub layer: Option<String>,
    pub tier: Option<CascadeTier>,
    pub matches: bool,
    pub token_dependencies: Vec<String>,
    pub source_uri: Option<String>,
    pub source_digest: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CascadeState {
    /// Rules in increasing precedence as exposed by the runtime's privacy-filtered trace.
    pub declarations: Vec<CascadeRule>,
    pub winner: Option<usize>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct CascadeChange {
    /// Node in the preview tree. Removed and entering nodes have one absent side.
    pub node: NodeId,
    pub property: String,
    pub change: Change<Option<CascadeState>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct AbiChange {
    pub symbol: String,
    pub change: Change<Option<String>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PrivacyChange {
    pub path: String,
    pub change: Change<Option<bool>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PatchImpactReport {
    pub survivors: Vec<ReloadSurvivor>,
    pub entering: Vec<NodeId>,
    pub cascade: Vec<CascadeChange>,
    pub bindgen_abi: Vec<AbiChange>,
    /// Changes in effective path redaction, without exposing path values.
    pub privacy: Vec<PrivacyChange>,
    pub privacy_generation: Change<u64>,
    /// Present when a restricted preview's GPU reservation changes.
    pub gpu_quota: Option<Change<GpuAdmissionBudget>>,
}

/// An independently mounted baseline owned by a preview session. Seed it with the
/// intended model, policy, and environment before asking for impact predictions.
#[derive(Debug)]
pub struct PatchPreview {
    pub tree: UiTree,
    pub store: DataStore,
    pub mount: MountedBlueprint,
}

/// Consume an isolated preview mount and apply the planned draft through the normal reload
/// path. Node IDs and resource decisions describe this preview's baseline and model.
/// The mount must come from the same ordered source projections as the snapshot.
/// `bindgen` supplies canonical ABI signatures by symbol for the linked before and after
/// modules, using the caller's pinned generation options and engine manifest.
pub fn preview_patch_impact(
    snapshot: &PatchSnapshot,
    plan: &PatchPlan,
    preview: PatchPreview,
    mut bindgen: impl FnMut(&CompiledModule) -> Result<BTreeMap<String, String>, String>,
) -> Result<PatchImpactReport, PatchError> {
    if plan.baseline != snapshot.baseline() || plan.edits.keys().ne(plan.drafts.keys()) {
        return Err(PatchError::Stale);
    }
    for (uri, draft) in &plan.drafts {
        let baseline = snapshot.sources.get(uri).ok_or(PatchError::Stale)?;
        let expected = baseline
            .apply(baseline.version(), &plan.edits[uri])
            .map_err(|_| PatchError::Stale)?;
        if draft.uri() != uri || draft.version() != expected.version() {
            return Err(PatchError::Stale);
        }
    }

    let PatchPreview {
        mut tree,
        mut store,
        mut mount,
    } = preview;
    let sources = snapshot
        .sources
        .iter()
        .map(|(uri, source)| (uri.as_str(), source.text()));
    let policy = mount.sandbox_policy();
    let restricted = policy.is_some();
    let baseline = load_candidate(snapshot, sources, policy).map_err(PatchError::Conflict)?;
    let mounted = mount.module().documents();
    if baseline
        .source_snapshots
        .iter()
        .map(|source| (source.uri(), source.bytes()))
        .ne(mounted
            .source_snapshots
            .iter()
            .map(|source| (source.uri(), source.bytes())))
        || baseline
            .dependencies
            .iter()
            .map(projection_identity)
            .ne(mounted.dependencies.iter().map(projection_identity))
    {
        return Err(PatchError::Stale);
    }
    let sources = snapshot
        .sources
        .iter()
        .map(|(uri, source)| (uri.as_str(), plan.drafts.get(uri).unwrap_or(source).text()));
    let candidate = load_candidate(snapshot, sources, policy).map_err(PatchError::Conflict)?;
    let cascade_before = cascade(&mount, &tree, &store, &mounted.source_snapshots);
    let abi_before = bindgen(mount.module()).map_err(PatchError::Conflict)?;
    let gpu_before = mount.gpu_admission_budget();
    let privacy_before = privacy(&store);
    let generation_before = store.privacy_generation();

    patch_blueprint(&mut tree, &mut store, &mut mount, candidate)
        .map_err(|error| PatchError::Conflict(error.to_string()))?;
    let reload = mount
        .reload_impact()
        .ok_or_else(|| PatchError::Conflict("reload omitted survivor decisions".into()))?;
    let cascade_after = cascade(
        &mount,
        &tree,
        &store,
        &mount.module().documents().source_snapshots,
    );
    let abi_after = bindgen(mount.module()).map_err(PatchError::Conflict)?;
    let gpu_after = mount.gpu_admission_budget();

    Ok(PatchImpactReport {
        survivors: reload.survivors.clone(),
        entering: reload.entering.clone(),
        cascade: diff(cascade_before, cascade_after)
            .map(|((node, property), change)| CascadeChange {
                node,
                property,
                change,
            })
            .collect(),
        bindgen_abi: diff(abi_before, abi_after)
            .map(|(symbol, change)| AbiChange { symbol, change })
            .collect(),
        privacy: diff(privacy_before, privacy(&store))
            .map(|(path, change)| PrivacyChange { path, change })
            .collect(),
        privacy_generation: Change {
            before: generation_before,
            after: store.privacy_generation(),
        },
        gpu_quota: (restricted && gpu_before != gpu_after).then_some(Change {
            before: gpu_before,
            after: gpu_after,
        }),
    })
}

fn privacy(store: &DataStore) -> BTreeMap<String, bool> {
    store
        .inspect_paths(usize::MAX)
        .map(|(path, name, _)| (name.to_owned(), store.is_diagnostic_redacted(path)))
        .collect()
}

fn projection_identity(
    dependency: &fret_data::asset::AssetDependency,
) -> (
    &fret_data::asset::AssetUri,
    u32,
    &str,
    &fret_data::asset::ImportProjection,
) {
    (
        &dependency.uri,
        dependency.file_id,
        &dependency.namespace,
        &dependency.projection,
    )
}

fn cascade(
    mount: &MountedBlueprint,
    tree: &UiTree,
    store: &DataStore,
    sources: &[Arc<SourceSnapshot>],
) -> BTreeMap<(NodeId, String), CascadeState> {
    let mut states = BTreeMap::new();
    for node in mount.live_nodes() {
        for trace in mount.cascade_trace(tree, store, node) {
            let declarations = trace
                .declarations
                .into_iter()
                .map(|rule| {
                    let location = rule.source.and_then(|span| {
                        let source = sources.get(span.file_id as usize)?;
                        let text = source
                            .bytes()
                            .get(span.start..span.start.checked_add(span.len)?)?;
                        Some((source.uri().map(ToString::to_string), crate::sha256(text)))
                    });
                    let (source_uri, source_digest) =
                        location.map_or((None, None), |(uri, digest)| (uri, Some(digest)));
                    CascadeRule {
                        property: rule.property.to_string(),
                        selector: rule.selector.map(|selector| selector.to_string()),
                        layer: rule.layer.map(|layer| layer.to_string()),
                        tier: rule.tier,
                        matches: rule.matches,
                        token_dependencies: rule
                            .token_dependencies
                            .into_iter()
                            .filter(|&path| !store.is_diagnostic_redacted(path))
                            .filter_map(|path| store.resolve_path(path).map(str::to_owned))
                            .collect(),
                        source_uri,
                        source_digest,
                    }
                })
                .collect();
            states.insert(
                (node, trace.property.to_string()),
                CascadeState {
                    declarations,
                    winner: trace.winner,
                },
            );
        }
    }
    states
}

fn diff<K: Ord + Clone, V: PartialEq>(
    mut before: BTreeMap<K, V>,
    mut after: BTreeMap<K, V>,
) -> impl Iterator<Item = (K, Change<Option<V>>)> {
    let keys: BTreeSet<_> = before.keys().chain(after.keys()).cloned().collect();
    keys.into_iter().filter_map(move |key| {
        let before = before.remove(&key);
        let after = after.remove(&key);
        (before != after).then_some((key, Change { before, after }))
    })
}
