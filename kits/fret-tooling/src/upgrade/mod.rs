//! Three-way registry import upgrades over exact projection bytes and the Fret CST.

mod merge;
#[cfg(not(target_arch = "wasm32"))]
mod native;
mod syntax;

use std::{
    collections::{BTreeMap, BTreeSet},
    io,
};

use fret_data::{
    asset::{AssetProvider, LoadOutcome, PackageRoots, load_blueprint},
    patch::CustomTagSpec,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::{
    ByteSpan,
    diagnostics::BlueprintChecks,
    overlay::ProjectionOverlay,
    registry_lock::{self, ProjectionLock, validate_relative_path},
    sha256,
};

pub use merge::{
    ChangeKind, ConflictKind, MergeResult, SemanticChange, UpgradeConflict, diff, merge,
};
#[cfg(not(target_arch = "wasm32"))]
pub use native::{NativeStage, NativeUpgradeFs};

/// Exact file bytes, keyed by portable paths relative to one import package.
pub type FileTree = BTreeMap<String, Vec<u8>>;

/// Source identity from the registry resolution, not from the local directory name.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectionSource {
    pub package: String,
    pub version: String,
    pub revision: String,
    pub entry: String,
}

/// Lossless base bytes live in SHA-256-addressed blobs. The CST can be rebuilt
/// from those bytes without a runtime, a registry, or a serialized parser ABI.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BaseFileSnapshot {
    pub sha256: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cst: Option<CstSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CstSnapshot {
    pub grammar_revision: u32,
    pub syntax_sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProjectionSnapshot {
    schema_version: u32,
    pub source: ProjectionSource,
    pub base_files: BTreeMap<String, BaseFileSnapshot>,
    pub installed_files: BTreeMap<String, String>,
}

impl ProjectionSnapshot {
    fn capture(
        source: ProjectionSource,
        base: &FileTree,
        files: &FileTree,
        side: InputSide,
    ) -> Result<Self, UpgradeError> {
        validate_file_paths(base)?;
        validate_file_paths(files)?;
        validate_source(&source, base)?;
        Ok(Self {
            schema_version: 1,
            source,
            base_files: base_metadata(base, side)?,
            installed_files: hashes(files),
        })
    }
}

/// Inputs for planning, or a candidate image ready for a transaction.
/// `base` is the pristine registry projection. `files` includes user edits.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpgradeState {
    pub files: FileTree,
    pub lock: Vec<u8>,
    pub snapshot: Vec<u8>,
    pub base: FileTree,
}

impl UpgradeState {
    /// Pin a newly installed projection, or seed a legacy lock from trusted,
    /// exact base bytes. Local files need not match the pristine base.
    pub fn capture(
        lock: &[u8],
        source: ProjectionSource,
        base: &FileTree,
        files: &FileTree,
    ) -> Result<Self, UpgradeError> {
        let mappings = registry_lock::read_package_mappings(lock)?;
        let mut lock = ProjectionLock::read(lock)?;
        let package = &source.package;
        let directory = mappings
            .get(package)
            .ok_or_else(|| UpgradeError::Integrity(format!("no import directory for {package}")))?;
        lock.packages.insert(package.clone(), directory.clone());
        if lock.install_projections.contains_key(package) {
            return Err(UpgradeError::Integrity(format!(
                "{package} already has an install projection"
            )));
        }
        Self::pin(
            lock,
            ProjectionSnapshot::capture(source, base, files, InputSide::Base)?,
            base.clone(),
            files.clone(),
        )
    }

    fn pin(
        mut lock: ProjectionLock,
        snapshot: ProjectionSnapshot,
        base: FileTree,
        files: FileTree,
    ) -> Result<Self, UpgradeError> {
        let package = snapshot.source.package.clone();
        let snapshot = serde_json::to_vec(&snapshot)?;
        lock.install_projections.insert(package, sha256(&snapshot));
        Ok(Self {
            files,
            lock: lock.bytes()?,
            snapshot,
            base,
        })
    }

    /// Verify the lock's snapshot address, the exact base file hashes and CST metadata.
    pub fn projection(&self) -> Result<ProjectionSnapshot, UpgradeError> {
        let lock = ProjectionLock::read(&self.lock)?;
        let snapshot: ProjectionSnapshot = serde_json::from_slice(&self.snapshot)?;
        let address = sha256(&self.snapshot);
        if snapshot.schema_version != 1
            || lock.install_projections.get(&snapshot.source.package) != Some(&address)
        {
            return Err(UpgradeError::Integrity(
                "invalid projection snapshot address or schema".into(),
            ));
        }
        validate_file_paths(&self.base)?;
        validate_file_paths(&self.files)?;
        validate_source(&snapshot.source, &self.base)?;
        if snapshot.base_files.len() != self.base.len()
            || self.base.iter().any(|(path, bytes)| {
                snapshot
                    .base_files
                    .get(path)
                    .is_none_or(|file| file.sha256 != sha256(bytes))
            })
            || snapshot.base_files != base_metadata(&self.base, InputSide::Base)?
        {
            return Err(UpgradeError::Integrity(
                "pristine base does not match its projection".into(),
            ));
        }
        validate_paths(snapshot.installed_files.keys().map(String::as_str))?;
        if snapshot
            .installed_files
            .values()
            .any(|digest| !registry_lock::valid_sha256(digest))
        {
            return Err(UpgradeError::Integrity(
                "invalid installed file digest".into(),
            ));
        }
        Ok(snapshot)
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileDrift {
    pub path: String,
    pub installed_sha256: Option<String>,
    pub local_sha256: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileUpgrade {
    pub path: String,
    pub base_sha256: Option<String>,
    pub before_sha256: Option<String>,
    pub upstream_sha256: Option<String>,
    pub after_sha256: Option<String>,
    pub local_changes: Vec<SemanticChange>,
    pub upstream_changes: Vec<SemanticChange>,
    pub conflicts: Vec<UpgradeConflict>,
}

/// An immutable publication candidate pinned to one exact local tree and lock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpgradePlan {
    source: ProjectionSource,
    before: UpgradeState,
    after: UpgradeState,
    drift: Vec<FileDrift>,
    files: Vec<FileUpgrade>,
}

impl UpgradePlan {
    pub fn is_empty(&self) -> bool {
        self.before == self.after && self.conflicts().next().is_none()
    }

    pub fn local_drift(&self) -> &[FileDrift] {
        &self.drift
    }

    pub fn files(&self) -> &[FileUpgrade] {
        &self.files
    }

    pub fn conflicts(&self) -> impl Iterator<Item = (&str, &UpgradeConflict)> {
        self.files.iter().flat_map(|file| {
            file.conflicts
                .iter()
                .map(|conflict| (file.path.as_str(), conflict))
        })
    }

    pub fn candidate(&self) -> &UpgradeState {
        &self.after
    }
}

/// Side of a document involved in a syntax diagnostic.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputSide {
    Base,
    Local,
    Upstream,
}

#[derive(Debug, Clone, PartialEq, Eq, Error)]
#[error("{side:?} source at byte {}: {code:?}: {message}", span.start)]
pub struct SyntaxError {
    pub side: InputSide,
    pub code: fret_syntax::DiagnosticCode,
    pub span: ByteSpan,
    pub message: String,
}

#[derive(Debug, Error)]
#[non_exhaustive]
pub enum UpgradeError {
    #[error(transparent)]
    Lock(#[from] registry_lock::LockReadError),
    #[error(transparent)]
    Json(#[from] serde_json::Error),
    #[error(transparent)]
    Path(#[from] registry_lock::InvalidRelativePath),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("projection integrity: {0}")]
    Integrity(String),
    #[error("{path}: {error}")]
    Syntax { path: String, error: SyntaxError },
    #[error("unresolved upgrade conflicts")]
    Conflicts,
    #[error("the installed tree or lock changed since the transaction was prepared")]
    Stale,
    #[error("staged file bytes differ from the planned candidate")]
    StageMismatch,
    #[error("{path}: candidate validation failed: {message}")]
    Validation { path: String, message: String },
}

/// Compute the file and CST changes without touching any filesystem.
pub fn plan(
    current: &UpgradeState,
    upstream: &ProjectionSource,
    files: &FileTree,
) -> Result<UpgradePlan, UpgradeError> {
    let snapshot = current.projection()?;
    validate_file_paths(files)?;
    validate_source(upstream, files)?;
    if snapshot.source.package != upstream.package {
        return Err(UpgradeError::Integrity(
            "upstream package differs from the install".into(),
        ));
    }
    let local_hashes = hashes(&current.files);
    let drift = path_union([&snapshot.installed_files, &local_hashes])
        .into_iter()
        .filter_map(|path| {
            let installed = snapshot.installed_files.get(path);
            let local = local_hashes.get(path);
            (installed != local).then(|| FileDrift {
                path: path.to_owned(),
                installed_sha256: installed.cloned(),
                local_sha256: local.cloned(),
            })
        })
        .collect();
    if snapshot.source == *upstream && current.base != *files {
        return Err(UpgradeError::Integrity(
            "different base bytes for the same upstream revision".into(),
        ));
    }
    let mut plan = UpgradePlan {
        source: upstream.clone(),
        before: current.clone(),
        after: current.clone(),
        drift,
        files: Vec::new(),
    };
    if snapshot.source == *upstream {
        return Ok(plan);
    }
    let mut output = FileTree::new();
    for path in path_union([&current.base, &current.files, files]) {
        let base = current.base.get(path);
        let local = current.files.get(path);
        let remote = files.get(path);
        let mut report = FileUpgrade {
            path: path.into(),
            base_sha256: snapshot
                .base_files
                .get(path)
                .map(|file| file.sha256.clone()),
            before_sha256: local_hashes.get(path).cloned(),
            upstream_sha256: remote.map(|bytes| sha256(bytes)),
            after_sha256: None,
            local_changes: Vec::new(),
            upstream_changes: Vec::new(),
            conflicts: Vec::new(),
        };
        let merged = merge_file(path, [base, local, remote], &mut report)?;
        if let Some(bytes) = merged {
            report.after_sha256 = Some(sha256(&bytes));
            output.insert(path.to_owned(), bytes);
        }
        if base != local || base != remote {
            plan.files.push(report);
        }
    }
    let next = ProjectionSnapshot::capture(upstream.clone(), files, &output, InputSide::Upstream)?;
    let mut lock = ProjectionLock::read(&current.lock)?;
    let address = sha256(&serde_json::to_vec(&next)?);
    let directory = &lock.packages[&upstream.package];
    let generation = format!(".fret-import-{address}");
    let directory = directory
        .rsplit_once('/')
        .map_or(generation.clone(), |(parent, _)| {
            format!("{parent}/{generation}")
        });
    validate_relative_path(&directory)?;
    lock.packages.insert(upstream.package.clone(), directory);
    plan.after = UpgradeState::pin(lock, next, files.clone(), output)?;
    Ok(plan)
}

fn merge_file(
    path: &str,
    [base, local, upstream]: [Option<&Vec<u8>>; 3],
    report: &mut FileUpgrade,
) -> Result<Option<Vec<u8>>, UpgradeError> {
    if is_fret(path)
        && let (Some(base), Some(local), Some(upstream)) = (base, local, upstream)
        && (base != local || base != upstream)
    {
        let result =
            merge::merge_bytes(base, local, upstream).map_err(|error| UpgradeError::Syntax {
                path: path.into(),
                error,
            })?;
        report.local_changes = result.local_changes;
        report.upstream_changes = result.upstream_changes;
        report.conflicts = result.conflicts;
        return Ok(Some(result.output.into_bytes()));
    }
    if is_fret(path) {
        let delta = |revised: Option<&Vec<u8>>, side| {
            merge::diff_bytes(base.map(Vec::as_slice), revised.map(Vec::as_slice), side).map_err(
                |error| UpgradeError::Syntax {
                    path: path.into(),
                    error,
                },
            )
        };
        if base != local {
            report.local_changes = delta(local, InputSide::Local)?;
        }
        if base != upstream {
            report.upstream_changes = delta(upstream, InputSide::Upstream)?;
        }
    }
    if local == upstream || upstream == base {
        return Ok(local.cloned());
    }
    if local == base {
        return Ok(upstream.cloned());
    }
    let describe = |bytes: Option<&Vec<u8>>| {
        bytes.map(|bytes| {
            if is_fret(path) {
                String::from_utf8(bytes.clone()).unwrap_or_else(|_| sha256(bytes))
            } else {
                sha256(bytes)
            }
        })
    };
    report.conflicts.push(UpgradeConflict {
        address: Vec::new(),
        kind: if local.is_none() || upstream.is_none() {
            ConflictKind::DeleteEdit
        } else if base.is_none() {
            ConflictKind::AddAdd
        } else {
            ConflictKind::EditEdit
        },
        base: describe(base),
        local: describe(local),
        upstream: describe(upstream),
    });
    Ok(local.cloned())
}

/// A staging handle owns only unpublished files and must discard them on drop.
/// `publish` compares `expected` again and makes the replacement visible as one
/// transaction. On error, it must leave the previous image visible.
pub trait UpgradeFs {
    type Stage;

    fn read(&self) -> Result<UpgradeState, UpgradeError>;
    fn stage(&mut self, replacement: &UpgradeState) -> io::Result<Self::Stage>;
    fn write(&mut self, stage: &mut Self::Stage, path: &str, bytes: &[u8]) -> io::Result<()>;
    fn read_stage(&self, stage: &Self::Stage) -> io::Result<FileTree>;
    fn publish(
        &mut self,
        stage: Self::Stage,
        expected: &UpgradeState,
        replacement: &UpgradeState,
    ) -> Result<(), UpgradeError>;
}

/// Exact rollback image and the published image it is allowed to replace.
/// A host may persist this receipt to make rollback available after restart.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpgradeReceipt {
    before: UpgradeState,
    after_sha256: String,
}

/// Stage and check a self-contained package with the standard Fret registrations.
pub fn apply(
    fs: &mut impl UpgradeFs,
    plan: &UpgradePlan,
) -> Result<Option<UpgradeReceipt>, UpgradeError> {
    apply_checked(fs, plan, None, &crate::standard_tags())
}

/// Stage and compile against injected dependencies and runtime tag registrations.
/// The fallback never supplies removed assets from the package being upgraded.
pub fn apply_checked(
    fs: &mut impl UpgradeFs,
    plan: &UpgradePlan,
    fallback: Option<&mut dyn AssetProvider>,
    tags: &[CustomTagSpec],
) -> Result<Option<UpgradeReceipt>, UpgradeError> {
    if plan.conflicts().next().is_some() {
        return Err(UpgradeError::Conflicts);
    }
    let current = fs.read()?;
    if current == plan.after {
        return Ok(None);
    }
    if current != plan.before {
        return Err(UpgradeError::Stale);
    }
    let stage = stage(fs, &plan.after)?;
    let staged = fs.read_stage(&stage)?;
    if staged != plan.after.files {
        return Err(UpgradeError::StageMismatch);
    }
    check_candidate(&plan.source, &staged, fallback, tags)?;
    let after_sha256 = state_digest(&plan.after)?;
    fs.publish(stage, &current, &plan.after)?;
    Ok(Some(UpgradeReceipt {
        before: current,
        after_sha256,
    }))
}

/// Restore exact pre-apply bytes without trying to recompile the old local tree.
pub fn rollback(fs: &mut impl UpgradeFs, receipt: &UpgradeReceipt) -> Result<(), UpgradeError> {
    let current = fs.read()?;
    if current == receipt.before {
        return Ok(());
    }
    if state_digest(&current)? != receipt.after_sha256
        || current.projection()?.source.package != receipt.before.projection()?.source.package
    {
        return Err(UpgradeError::Stale);
    }
    let stage = stage(fs, &receipt.before)?;
    if fs.read_stage(&stage)? != receipt.before.files {
        return Err(UpgradeError::StageMismatch);
    }
    fs.publish(stage, &current, &receipt.before)
}

fn stage<F: UpgradeFs>(fs: &mut F, state: &UpgradeState) -> Result<F::Stage, UpgradeError> {
    let mut stage = fs.stage(state)?;
    for (path, bytes) in &state.files {
        fs.write(&mut stage, path, bytes)?;
    }
    Ok(stage)
}

fn state_digest(state: &UpgradeState) -> Result<String, serde_json::Error> {
    Ok(sha256(&serde_json::to_vec(&(
        hashes(&state.files),
        sha256(&state.lock),
        sha256(&state.snapshot),
        hashes(&state.base),
    ))?))
}

fn check_candidate(
    source: &ProjectionSource,
    files: &FileTree,
    fallback: Option<&mut dyn AssetProvider>,
    tags: &[CustomTagSpec],
) -> Result<(), UpgradeError> {
    let mut roots = fallback
        .as_deref()
        .map_or_else(PackageRoots::new, |provider| {
            provider.package_roots().clone()
        });
    roots
        .insert(&source.package)
        .map_err(registry_lock::LockReadError::from)?;
    let validation = |path: &str, message: String| UpgradeError::Validation {
        path: path.into(),
        message,
    };
    if !files.contains_key(&source.entry) {
        return Err(validation(
            &source.entry,
            "the upgraded entry is missing".into(),
        ));
    }
    let mut provider = ProjectionOverlay {
        roots,
        package: &source.package,
        files,
        fallback,
    };
    let mut checked = BTreeSet::new();
    for (path, bytes) in files.iter().filter(|(path, _)| is_fret(path)) {
        syntax::parse(bytes, InputSide::Local)
            .map_err(|error| validation(path, error.to_string()))?;
    }
    for path in std::iter::once(&source.entry).chain(files.keys().filter(|path| is_fret(path))) {
        let name = format!("{}/{path}", source.package);
        if !checked.insert(name.clone()) {
            continue;
        }
        let uri = provider
            .roots
            .resolve(&name)
            .map_err(|error| validation(path, error.to_string()))?;
        let result = load_blueprint(&mut provider, &uri)
            .map_err(|error| validation(path, error.to_string()))?;
        let LoadOutcome::Ready(blueprint) = result else {
            return Err(validation(path, "candidate has pending imports".into()));
        };
        checked.extend(
            blueprint
                .dependencies
                .iter()
                .map(|dep| dep.uri.as_str().to_owned()),
        );
        let mut checks = BlueprintChecks::with_library_palettes();
        let (_, mut diagnostics) = checks.check(&blueprint, &mut provider, tags);
        diagnostics.extend(checks.finish());
        if let Some(error) = diagnostics
            .iter()
            .find(|item| item.severity == crate::Severity::Error)
        {
            return Err(validation(path, error.compact()));
        }
    }
    Ok(())
}

fn validate_source(source: &ProjectionSource, files: &FileTree) -> Result<(), UpgradeError> {
    PackageRoots::new()
        .insert(&source.package)
        .map_err(registry_lock::LockReadError::from)?;
    validate_relative_path(&source.entry)?;
    if source.version.trim().is_empty()
        || source.revision.trim().is_empty()
        || !is_fret(&source.entry)
        || !files.contains_key(&source.entry)
    {
        return Err(UpgradeError::Integrity(
            "projection needs a version, revision, and .fret entry".into(),
        ));
    }
    Ok(())
}

fn base_metadata(
    files: &FileTree,
    side: InputSide,
) -> Result<BTreeMap<String, BaseFileSnapshot>, UpgradeError> {
    files
        .iter()
        .map(|(path, bytes)| {
            let cst = if is_fret(path) {
                let parsed = syntax::parse(bytes, side).map_err(|error| UpgradeError::Syntax {
                    path: path.clone(),
                    error,
                })?;
                Some(CstSnapshot {
                    grammar_revision: 1,
                    syntax_sha256: syntax::digest(&parsed.root()),
                })
            } else {
                None
            };
            Ok((
                path.clone(),
                BaseFileSnapshot {
                    sha256: sha256(bytes),
                    cst,
                },
            ))
        })
        .collect()
}

fn hashes(files: &FileTree) -> BTreeMap<String, String> {
    files
        .iter()
        .map(|(path, bytes)| (path.clone(), sha256(bytes)))
        .collect()
}

fn path_union<V, const N: usize>(trees: [&BTreeMap<String, V>; N]) -> BTreeSet<&str> {
    trees
        .into_iter()
        .flat_map(|tree| tree.keys().map(String::as_str))
        .collect()
}

fn is_fret(path: &str) -> bool {
    path.rsplit_once('.')
        .is_some_and(|(_, extension)| extension.eq_ignore_ascii_case("fret"))
}

fn validate_file_paths(tree: &FileTree) -> Result<(), UpgradeError> {
    validate_paths(tree.keys().map(String::as_str))
}

fn validate_paths<'a>(paths: impl Iterator<Item = &'a str>) -> Result<(), UpgradeError> {
    let mut seen = BTreeMap::new();
    for path in paths {
        validate_relative_path(path)?;
        for end in path
            .match_indices('/')
            .map(|(end, _)| end)
            .chain([path.len()])
        {
            let prefix = &path[..end];
            let file = end == path.len();
            if let Some((previous, previous_file)) =
                seen.insert(prefix.to_lowercase(), (prefix, file))
                && (previous != prefix || previous_file || file)
            {
                return Err(UpgradeError::Integrity(format!(
                    "file paths collide at {prefix:?} and {previous:?}"
                )));
            }
        }
    }
    Ok(())
}
