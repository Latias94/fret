use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use fret_data::{
    BlueprintError, SandboxPolicy, UiBlueprint,
    asset::{
        AssetProvider, AssetRef, AssetStatus, AssetUri, LoadOutcome, PackageRoots, load_blueprint,
    },
    patch::{CompiledModule, CustomTagSpec},
    schema::DescriptorCatalog,
};
use fret_tooling::{
    Applicability, Diagnostic, ProjectSchema, Severity, Source, SourceOverlay, apply_fixes,
    catalog::{TagScope, standard_descriptor_catalog},
    check_blueprint, check_error,
    diagnostics::{
        BlueprintChecks, SourceDiagnostic, distinct_compiler_diagnostics, projection_diagnostics,
        source_diagnostics,
    },
    semantic::{DocumentIndex, Projection},
    sha256,
};

use crate::{
    CliResult,
    files::{Files, Sources, read_source},
    transaction::{Write, publish, workspace_path},
    write_output,
};

#[derive(Debug, Default, Clone, Copy)]
pub(super) enum Format {
    #[default]
    Human,
    Compact,
    Json,
}

impl Format {
    pub fn parse(value: &str) -> CliResult<Self> {
        match value {
            "human" => Ok(Self::Human),
            "compact" => Ok(Self::Compact),
            "json" => Ok(Self::Json),
            _ => Err(format!("unknown format {value:?}").into()),
        }
    }
}

#[derive(Debug, Default)]
pub(super) struct Options {
    pub format: Format,
    pub deny_warnings: bool,
    pub schema_output: Option<Option<PathBuf>>,
    pub fix: bool,
    pub sandbox: bool,
    pub max_nodes: Option<usize>,
    pub max_backdrop_blurs: Option<u32>,
}

impl Options {
    fn policy(&self) -> Option<SandboxPolicy> {
        self.sandbox.then(|| {
            let mut policy = SandboxPolicy::default();
            if let Some(value) = self.max_nodes {
                policy.limits.max_nodes = value;
            }
            if let Some(value) = self.max_backdrop_blurs {
                policy.limits.gpu.max_backdrop_blurs = value;
            }
            policy
        })
    }
}

#[derive(Debug)]
pub(super) struct Report {
    pub diagnostics: Vec<Diagnostic>,
    pub schema: Option<ProjectSchema>,
}

impl Report {
    pub fn successful(&self, deny_warnings: bool) -> bool {
        !self
            .diagnostics
            .iter()
            .any(|diagnostic| deny_warnings || diagnostic.severity == Severity::Error)
    }
}

pub(super) fn run(
    input: &Path,
    sources: &Sources,
    tags: &[CustomTagSpec],
    entry: Option<&str>,
    options: Options,
) -> CliResult<bool> {
    let (mut files, path) = sources.resolve(input)?;
    let (uris, project) = files.project_uris(&path)?;
    let mut provider = files.provider()?;
    let report = if options.fix {
        fix(
            &files,
            &mut *provider,
            &uris,
            project,
            tags,
            entry,
            &options,
        )?
    } else {
        inspect_with_policy(
            &mut *provider,
            &uris,
            project,
            tags,
            entry,
            options.schema_output.is_some(),
            options.policy().as_ref(),
        )?
    };
    let success = report.successful(options.deny_warnings);
    let schema_stdout = success && matches!(options.schema_output, Some(None));
    match options.format {
        Format::Human => {
            for item in &report.diagnostics {
                eprintln!("{item}");
            }
        }
        Format::Compact => {
            for item in &report.diagnostics {
                if schema_stdout {
                    eprintln!("{}", item.compact());
                } else {
                    println!("{}", item.compact());
                }
            }
        }
        Format::Json => {
            let output = Diagnostic::render_json(&report.diagnostics)?;
            if !schema_stdout {
                println!("{output}");
            } else if !report.diagnostics.is_empty() {
                eprintln!("{output}");
            }
        }
    }
    if success && let (Some(file), Some(schema)) = (options.schema_output, report.schema) {
        let mut schema: serde_json::Value = serde_json::from_str(&schema.to_json()?)?;
        schema["descriptor_catalog"] = serde_json::to_value(standard_descriptor_catalog())?;
        write_output(file.as_deref(), &serde_json::to_string_pretty(&schema)?)?;
    }
    Ok(success)
}

pub(super) fn inspect(
    provider: &mut dyn AssetProvider,
    uris: &[AssetUri],
    project: bool,
    tags: &[CustomTagSpec],
    entry: Option<&str>,
    schema: bool,
) -> CliResult<Report> {
    inspect_with_policy(provider, uris, project, tags, entry, schema, None)
}

fn inspect_with_policy(
    provider: &mut dyn AssetProvider,
    uris: &[AssetUri],
    project: bool,
    tags: &[CustomTagSpec],
    entry: Option<&str>,
    schema: bool,
    policy: Option<&SandboxPolicy>,
) -> CliResult<Report> {
    let mut candidates = BTreeMap::new();
    let mut imported = BTreeSet::new();
    let mut diagnostics = Vec::new();
    for uri in uris {
        if project && imported.contains(uri.as_str()) {
            continue;
        }
        let mut assets = CheckAssets {
            provider,
            fetched: BTreeMap::new(),
            recovery: None,
        };
        match load_blueprint(&mut assets, uri) {
            Ok(LoadOutcome::Ready(blueprint)) => {
                let files: BTreeSet<_> = blueprint
                    .declarations
                    .iter()
                    .map(|node| node.span.file_id)
                    .collect();
                for dep in blueprint
                    .dependencies
                    .iter()
                    .filter(|dep| dep.file_id != 0 && files.contains(&dep.file_id))
                {
                    imported.insert(dep.uri.as_str().to_owned());
                    candidates.remove(dep.uri.as_str());
                }
                candidates.insert(uri.as_str(), blueprint);
            }
            Ok(LoadOutcome::Pending { .. }) => {
                diagnostics.push(Diagnostic::unresolved(
                    uri.as_str(),
                    "waiting for an imported asset",
                ));
                diagnostics.extend(assets.source_warnings());
            }
            Err(error) => {
                diagnostics.extend(assets.recover(&error, uri, tags));
                diagnostics.extend(assets.source_warnings());
            }
        }
    }
    let mut schema = schema.then(|| ProjectSchema::new(tags));
    let mut entry_found = entry.is_none();
    let mut checks = if entry.is_none() && policy.is_none() {
        BlueprintChecks::with_library_palettes()
    } else {
        BlueprintChecks::default()
    };
    for (uri, blueprint) in &candidates {
        if let Some(policy) = policy {
            diagnostics.extend(fret_tooling::sandbox::preflight(
                blueprint, tags, policy, uri,
            ));
        }
        let (compiled, compiler) = checks.check(blueprint, provider, tags);
        diagnostics.extend(merge_source_diagnostics(
            blueprint,
            provider.package_roots(),
            compiler,
        ));
        let Some(compiled) = compiled else {
            continue;
        };
        if let Some(entry) = entry {
            match compiled.manifest(entry) {
                Ok(manifest) => {
                    entry_found = true;
                    if let Some(schema) = &mut schema {
                        schema.add(blueprint, &manifest);
                    }
                    continue;
                }
                Err(error) if !project => diagnostics.extend(check_error(&error, uri, tags)),
                Err(_) => {}
            }
        }
        if let Some(schema) = &mut schema {
            schema.add(blueprint, &compiled.manifest_all()?);
        }
    }
    diagnostics.extend(checks.finish());
    if !project && entry.is_none() {
        for item in &mut diagnostics {
            if item.message.starts_with("undefined token ")
                || item.message.starts_with("token ") && item.message.contains("import visibility")
            {
                item.message
                    .push_str("\nhelp: import a theme module or check via --entry");
            }
        }
    }
    if !entry_found
        && !diagnostics
            .iter()
            .any(|item| item.severity == Severity::Error)
        && let Some(entry) = entry
    {
        let uri = uris.first().map_or("<entry>", AssetUri::as_str);
        diagnostics.push(Diagnostic::unresolved(
            uri,
            format!("unknown template `{entry}`"),
        ));
    }
    // Match the scope of the explicit check, including every package in a directory check.
    let target_packages: BTreeSet<_> = uris.iter().filter_map(AssetUri::package_id).collect();
    diagnostics.retain(|item| {
        item.severity == Severity::Error
            || !item.uri.starts_with('@')
            || AssetUri::new(&item.uri).ok().is_none_or(|uri| {
                uri.package_id()
                    .is_none_or(|package| target_packages.contains(package))
            })
    });
    diagnostics.sort_by(|a, b| {
        (&a.uri, a.span, a.severity, a.code, &a.message)
            .cmp(&(&b.uri, b.span, b.severity, b.code, &b.message))
    });
    diagnostics.dedup();
    Ok(Report {
        diagnostics,
        schema,
    })
}

pub(super) fn load_diagnostics(
    error: &BlueprintError,
    uri: &AssetUri,
    tags: &[CustomTagSpec],
) -> Vec<Diagnostic> {
    let catalog = standard_descriptor_catalog();
    let diagnostics = load_syntax_diagnostics(error, uri, &catalog);
    if diagnostics.is_empty() {
        check_error(error, uri.as_str(), tags)
    } else {
        diagnostics
    }
}

fn load_syntax_diagnostics(
    error: &BlueprintError,
    uri: &AssetUri,
    catalog: &DescriptorCatalog,
) -> Vec<Diagnostic> {
    let mut checked = BTreeSet::new();
    let mut diagnostics = Vec::new();
    for item in &error.diagnostics {
        let uri = item.uri.as_deref().unwrap_or(uri.as_str());
        if checked.insert(uri) {
            diagnostics.extend(syntax_diagnostics(uri, item.source().bytes(), catalog));
        }
    }
    diagnostics
}

fn syntax_diagnostics(uri: &str, bytes: &[u8], catalog: &DescriptorCatalog) -> Vec<Diagnostic> {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return Vec::new();
    };
    let index = DocumentIndex::new(uri, text);
    if index.parse().is_ok() {
        return Vec::new();
    }
    convert_source_diagnostics(
        &index,
        bytes,
        source_diagnostics(&index, catalog, &TagScope::default()),
    )
}

fn convert_source_diagnostics(
    index: &DocumentIndex,
    bytes: &[u8],
    diagnostics: Vec<SourceDiagnostic>,
) -> Vec<Diagnostic> {
    // An oversized source gives the parser an empty snapshot for its limit diagnostic.
    let revision = (index.source().len() != bytes.len()).then(|| sha256(bytes));
    diagnostics
        .into_iter()
        .map(|item| {
            let mut diagnostic = item.into_diagnostic();
            if let Some(revision) = &revision {
                diagnostic.version = Some(revision.clone());
            }
            diagnostic
        })
        .collect()
}

struct CheckAssets<'a> {
    provider: &'a mut dyn AssetProvider,
    fetched: BTreeMap<String, AssetStatus>,
    recovery: Option<SyntaxRecovery>,
}

struct SyntaxRecovery {
    catalog: DescriptorCatalog,
    damaged: BTreeSet<String>,
    diagnostics: Vec<Diagnostic>,
}

impl CheckAssets<'_> {
    fn source_warnings(&self) -> impl Iterator<Item = Diagnostic> {
        let sources = self
            .fetched
            .iter()
            .filter_map(|(uri, status)| match status {
                AssetStatus::Ready { bytes, .. } => Some((uri.as_str(), bytes.as_ref())),
                _ => None,
            });
        inspect_sources(sources, self.package_roots())
            .into_iter()
            .filter(|item| item.severity == Severity::Warning)
    }

    fn recover(
        &mut self,
        error: &BlueprintError,
        uri: &AssetUri,
        tags: &[CustomTagSpec],
    ) -> Vec<Diagnostic> {
        let catalog = standard_descriptor_catalog();
        let diagnostics = load_syntax_diagnostics(error, uri, &catalog);
        if diagnostics.is_empty() {
            return check_error(error, uri.as_str(), tags);
        }
        self.recovery = Some(SyntaxRecovery {
            damaged: diagnostics.iter().map(|item| item.uri.clone()).collect(),
            catalog,
            diagnostics,
        });
        // The same loader counts damaged sources as pending projections and keeps its graph limits.
        let outcome = load_blueprint(self, uri);
        let SyntaxRecovery {
            damaged,
            mut diagnostics,
            ..
        } = self.recovery.take().expect("active syntax recovery");
        match outcome {
            Err(error) => diagnostics.extend(check_error(&error, uri.as_str(), tags)),
            Ok(LoadOutcome::Pending { uris, .. })
                if uris.iter().any(|uri| !damaged.contains(uri.as_str())) =>
            {
                diagnostics.push(Diagnostic::unresolved(
                    uri.as_str(),
                    "waiting for an imported asset",
                ));
            }
            Ok(_) => {}
        }
        diagnostics
    }
}

impl AssetProvider for CheckAssets<'_> {
    fn package_roots(&self) -> &PackageRoots {
        self.provider.package_roots()
    }

    fn supports_scheme(&self, scheme: &str) -> bool {
        self.provider.supports_scheme(scheme)
    }

    fn fetch(&mut self, uri: &str) -> AssetStatus {
        if let Some(status) = self.fetched.get(uri) {
            if self
                .recovery
                .as_ref()
                .is_some_and(|recovery| recovery.damaged.contains(uri))
            {
                return AssetStatus::Pending;
            }
            return status.clone();
        }
        let status = self.provider.fetch(uri);
        self.fetched.insert(uri.to_owned(), status.clone());
        if let Some(recovery) = &mut self.recovery
            && let AssetStatus::Ready { bytes, .. } = &status
        {
            let diagnostics = syntax_diagnostics(uri, bytes.as_ref(), &recovery.catalog);
            if !diagnostics.is_empty() {
                recovery.damaged.insert(uri.to_owned());
                recovery.diagnostics.extend(diagnostics);
                return AssetStatus::Pending;
            }
        }
        status
    }

    fn revision(&self, uri: &str) -> Option<u64> {
        self.provider.revision(uri)
    }
}

pub(super) fn inspect_blueprint(
    blueprint: &UiBlueprint,
    provider: &mut dyn AssetProvider,
    tags: &[CustomTagSpec],
) -> (Option<std::sync::Arc<CompiledModule>>, Vec<Diagnostic>) {
    let (compiled, compiler) = check_blueprint(blueprint, provider, tags);
    (
        compiled,
        merge_source_diagnostics(blueprint, provider.package_roots(), compiler),
    )
}

fn merge_source_diagnostics(
    blueprint: &UiBlueprint,
    roots: &PackageRoots,
    compiler: Vec<Diagnostic>,
) -> Vec<Diagnostic> {
    let sources = blueprint.source_snapshots.iter().map(|snapshot| {
        (
            snapshot.uri().map_or("<source>", AssetUri::as_str),
            snapshot.bytes(),
        )
    });
    let mut diagnostics = inspect_sources(sources, roots);
    diagnostics.extend(distinct_compiler_diagnostics(&diagnostics, compiler));
    diagnostics
}

fn inspect_sources<'a>(
    sources: impl Iterator<Item = (&'a str, &'a [u8])>,
    roots: &PackageRoots,
) -> Vec<Diagnostic> {
    let catalog = standard_descriptor_catalog();
    let mut documents = BTreeMap::new();
    for (uri, bytes) in sources {
        if let Ok(text) = std::str::from_utf8(bytes) {
            documents
                .entry(uri)
                .or_insert_with(|| (DocumentIndex::new(uri, text), bytes));
        }
    }
    let projections: Vec<_> = documents
        .values()
        .map(|(index, _)| {
            let uri = AssetUri::new(index.uri()).ok();
            let imports = index
                .imports()
                .iter()
                .filter_map(|import| {
                    let uri = uri.as_ref()?;
                    let target = roots
                        .resolve_ref(uri, &AssetRef::new(&import.path).ok()?)
                        .ok()?;
                    Some((import.path.clone(), target.to_string()))
                })
                .collect();
            Projection { index, imports }
        })
        .collect();
    let mut diagnostics = Vec::new();
    for (projection, (_, bytes)) in projections.iter().zip(documents.values()) {
        let scope = TagScope::for_document(projection.index, &catalog, |path| {
            AssetUri::new(projection.imports.get(path)?).ok()
        });
        let items = projection_diagnostics(projection, &projections, &catalog, &scope);
        diagnostics.extend(convert_source_diagnostics(projection.index, bytes, items));
    }
    diagnostics
}

fn fix(
    files: &Files,
    provider: &mut dyn AssetProvider,
    uris: &[AssetUri],
    project: bool,
    tags: &[CustomTagSpec],
    entry: Option<&str>,
    options: &Options,
) -> CliResult<Report> {
    let root = files.root();
    let mut originals = BTreeMap::new();
    let mut overlay = BTreeMap::<String, Source>::new();
    let mut applied = BTreeSet::new();
    let mut original_report = None;
    let policy = options.policy();
    let report = loop {
        let mut provider = SourceOverlay {
            provider,
            sources: &overlay,
        };
        let report = inspect_with_policy(
            &mut provider,
            uris,
            project,
            tags,
            entry,
            options.schema_output.is_some(),
            policy.as_ref(),
        )?;
        let mut edits = BTreeMap::<_, Vec<_>>::new();
        for item in report.diagnostics.iter().filter(|item| {
            !item.edits.is_empty()
                && matches!(
                    item.applicability,
                    None | Some(Applicability::MachineApplicable)
                )
        }) {
            edits
                .entry(item.uri.clone())
                .or_default()
                .push(item.clone());
        }
        let mut changed = false;
        for (uri, edits) in edits {
            let Some(path) = files
                .disk_path(&AssetUri::new(&uri)?)
                .filter(|path| path.starts_with(root))
            else {
                continue;
            };
            let path = workspace_path(root, &path)?;
            let source = if let Some(source) = overlay.get(&uri) {
                source.clone()
            } else {
                let text = String::from_utf8(read_source(root, &path)?)?;
                let source = Source::new(&uri, text);
                originals.insert(uri.clone(), (path, source.clone()));
                source
            };
            if !applied.insert((uri.clone(), source.version().to_owned())) {
                return Err(
                    format!("{uri}: automatic fixes repeated for the same source version").into(),
                );
            }
            overlay.insert(uri, apply_fixes(&source, &edits)?);
            changed = true;
        }
        if !changed {
            if !report.successful(options.deny_warnings) {
                // Every returned span and version must describe the files still on disk.
                return Ok(original_report.unwrap_or(report));
            }
            break report;
        }
        if original_report.is_none() {
            original_report = Some(report);
        }
    };
    let writes = overlay
        .into_iter()
        .filter_map(|(uri, edited)| {
            let (path, original) = originals.remove(&uri)?;
            (original != edited).then(|| Write {
                path,
                before: Some(original.text().as_bytes().to_vec()),
                after: edited.text().as_bytes().to_vec(),
            })
        })
        .collect::<Vec<_>>();
    if !writes.is_empty() {
        publish(root, writes)?;
    }
    Ok(report)
}
