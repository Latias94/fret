use std::collections::{BTreeMap, BTreeSet};

use fret_core::{NodeId, UiTree};
use fret_data::{
    DataStore,
    patch::{CompiledModule, GpuAdmissionBudget, MountedBlueprint},
    runtime::FretBundle,
};
use serde::Serialize;

use super::{PatchError, PatchPlan, PatchSnapshot, load_candidate};

pub use fret_data::patch::{
    ReloadDecision, ReloadEvidence, ReloadResetReason, ReloadResources, ReloadSurvivor,
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Change<T> {
    pub before: T,
    pub after: T,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PresentationChange {
    pub node: NodeId,
    pub property: String,
    pub change: Change<Option<PresentationProperty>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct PresentationProperty {
    pub origin: &'static str,
    pub value_digest: String,
    pub dependencies: Vec<String>,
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
    pub presentation: Vec<PresentationChange>,
    pub bundle_hash: Change<String>,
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
    bindgen: impl FnMut(&CompiledModule) -> Result<BTreeMap<String, String>, String>,
) -> Result<PatchImpactReport, PatchError> {
    let policy = preview.mount.sandbox_policy().cloned();
    preview_patch_impact_with(
        snapshot,
        plan,
        preview,
        |draft| {
            let sources = snapshot.sources.iter().map(|(uri, source)| {
                let edited = draft.and_then(|drafts| drafts.get(uri)).unwrap_or(source);
                (uri.as_str(), edited.text())
            });
            load_candidate(snapshot, sources, policy.as_ref())
        },
        bindgen,
    )
}

/// Measures reload impact using a host's canonical package compiler and unchanged package inputs.
/// The `load` callback reproduces the pinned baseline with `None` and overlays drafts otherwise.
pub fn preview_patch_impact_with(
    snapshot: &PatchSnapshot,
    plan: &PatchPlan,
    preview: PatchPreview,
    mut load: impl FnMut(
        Option<&BTreeMap<String, crate::Source>>,
    ) -> Result<fret_data::UiBlueprint, String>,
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
    let restricted = mount.sandbox_policy().is_some();
    let baseline = load(None).map_err(PatchError::Conflict)?;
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
    let candidate = load(Some(&plan.drafts)).map_err(PatchError::Conflict)?;
    let presentation_before = presentation(&mount, &tree, &store);
    let bundle_before = bundle_hash(mount.module())?;
    let abi_before = bindgen(mount.module()).map_err(PatchError::Conflict)?;
    let gpu_before = mount.gpu_admission_budget();
    let privacy_before = privacy(&store);
    let generation_before = store.privacy_generation();

    store
        .reload_mount_with(&mut tree, &mut mount, candidate, &mut ())
        .map_err(|error| PatchError::Conflict(error.to_string()))?;
    let reload = mount
        .reload_impact()
        .ok_or_else(|| PatchError::Conflict("reload omitted survivor decisions".into()))?;
    let presentation_after = presentation(&mount, &tree, &store);
    let bundle_after = bundle_hash(mount.module())?;
    let abi_after = bindgen(mount.module()).map_err(PatchError::Conflict)?;
    let gpu_after = mount.gpu_admission_budget();

    Ok(PatchImpactReport {
        survivors: reload.survivors.clone(),
        entering: reload.entering.clone(),
        bundle_hash: Change {
            before: bundle_before,
            after: bundle_after,
        },
        presentation: diff(presentation_before, presentation_after)
            .map(|((node, property), change)| PresentationChange {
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

fn bundle_hash(module: &CompiledModule) -> Result<String, PatchError> {
    let bytes = module
        .fretb_bytes()
        .ok_or_else(|| PatchError::Conflict("missing ABI v1 bundle".into()))?;
    FretBundle::from_fretb(bytes, &Default::default())
        .map_err(|error| PatchError::Conflict(error.to_string()))?;
    Ok(crate::sha256(bytes))
}

fn presentation(
    mount: &MountedBlueprint,
    tree: &UiTree,
    store: &DataStore,
) -> BTreeMap<(NodeId, String), PresentationProperty> {
    let mut states = BTreeMap::new();
    for node in mount.live_nodes() {
        let Some(trace) = mount.style_trace(tree, store, node) else {
            continue;
        };
        for (property, value, origin, reads) in trace {
            let Some(value) = value else { continue };
            states.insert(
                (node, property.to_owned()),
                PresentationProperty {
                    origin,
                    value_digest: crate::sha256(format!("{value:?}").as_bytes()),
                    dependencies: reads
                        .into_iter()
                        .filter(|&path| !store.is_diagnostic_redacted(path))
                        .filter_map(|path| store.resolve_path(path).map(str::to_owned))
                        .collect(),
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
