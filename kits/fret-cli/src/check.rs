use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
};

use fret_data::{
    BlueprintError, SandboxPolicy, UiBlueprint,
    asset::{
        AssetProvider, AssetRef, AssetStatus, AssetUri, LoadOutcome, PackageRoots, load_blueprint,
    },
    patch::CompiledModule,
    schema::DescriptorCatalog,
};
use fret_tooling::{
    Applicability, Diagnostic, ProjectSchema, Severity, Source, SourceOverlay, apply_fixes,
    catalog::{ProjectCatalog, ProjectCatalogError, TagScope},
    check_blueprint, check_error, check_error_with_file_uris,
    diagnostics::{
        SourceDiagnostic, deprecation_diagnostics, distinct_compiler_diagnostics,
        projection_diagnostics, source_diagnostics,
    },
    project::ProjectCompilation,
    semantic::{DocumentIndex, Projection},
    sha256,
};

use crate::{
    CliResult,
    files::{Files, Sources, read_source},
    transaction::{Write, workspace_path},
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
    entry: Option<&str>,
    options: Options,
) -> CliResult<bool> {
    let resolved = if options.fix {
        sources.resolve_for_write(input)
    } else {
        sources.resolve(input)
    };
    let (mut files, path) = match resolved {
        Ok(files) => files,
        Err(error) => {
            let error = error.downcast::<ProjectCatalogError>()?;
            let diagnostic = error.diagnostic(&error.path.to_string_lossy());
            write_diagnostics(options.format, &[diagnostic], false)?;
            return Ok(false);
        }
    };
    let (uris, project) = files.project_uris(&path)?;
    let catalog = files.catalog();
    let mut provider = files.provider()?;
    let report = if options.fix {
        fix(
            &files,
            &mut *provider,
            &uris,
            project,
            entry,
            &options,
            || {
                let (mut fresh, path) = sources.resolve(input)?;
                let (uris, project) = fresh.project_uris(&path)?;
                Ok((fresh, uris, project))
            },
        )?
    } else {
        inspect(
            &files,
            &mut *provider,
            &uris,
            project,
            entry,
            options.schema_output.is_some(),
            options.policy().as_ref(),
        )?
    };
    let success = report.successful(options.deny_warnings);
    let schema_stdout = success && matches!(options.schema_output, Some(None));
    write_diagnostics(options.format, &report.diagnostics, schema_stdout)?;
    if success && let (Some(file), Some(schema)) = (options.schema_output, report.schema) {
        let mut schema: serde_json::Value = serde_json::from_str(&schema.to_json()?)?;
        schema["descriptor_catalog"] = serde_json::to_value(catalog.descriptors())?;
        write_output(file.as_deref(), &serde_json::to_string_pretty(&schema)?)?;
    }
    Ok(success)
}

fn write_diagnostics(
    format: Format,
    diagnostics: &[Diagnostic],
    schema_stdout: bool,
) -> CliResult<()> {
    match format {
        Format::Human => {
            for item in diagnostics {
                eprintln!("{item}");
            }
        }
        Format::Compact => {
            for item in diagnostics {
                if schema_stdout {
                    eprintln!("{}", item.compact());
                } else {
                    println!("{}", item.compact());
                }
            }
        }
        Format::Json => {
            let output = Diagnostic::render_json(diagnostics)?;
            if !schema_stdout {
                println!("{output}");
            } else if !diagnostics.is_empty() {
                eprintln!("{output}");
            }
        }
    }
    Ok(())
}

pub(super) fn inspect(
    files: &Files,
    provider: &mut dyn AssetProvider,
    uris: &[AssetUri],
    project: bool,
    entry: Option<&str>,
    schema: bool,
    policy: Option<&SandboxPolicy>,
) -> CliResult<Report> {
    inspect_target(
        files,
        provider,
        uris,
        Inspection {
            project,
            entry,
            schema,
            policy,
        },
        &BTreeMap::new(),
    )
    .map(|(report, _)| report)
}

#[derive(Clone, Copy)]
struct Inspection<'a> {
    project: bool,
    entry: Option<&'a str>,
    schema: bool,
    policy: Option<&'a SandboxPolicy>,
}

fn inspect_target(
    files: &Files,
    provider: &mut dyn AssetProvider,
    uris: &[AssetUri],
    inspection: Inspection<'_>,
    overlay: &BTreeMap<String, Source>,
) -> CliResult<(Report, String)> {
    let Inspection {
        project,
        entry,
        schema,
        policy,
    } = inspection;
    let mut provider = SourceOverlay {
        provider,
        sources: overlay,
    };
    let mut evidence = crate::ai::ReadSet::new(&mut provider);
    let package = files.compile_target(uris, overlay)?;
    let inputs = package.as_ref().map(ProjectCompilation::input_digest);
    let catalog = files.catalog();
    let report = if let Some(package) = package {
        inspect_package(package, catalog, &mut evidence, uris, entry, schema, policy)?
    } else {
        inspect_sources_with_policy(&mut evidence, uris, project, catalog, entry, schema, policy)?
    };
    let digest = fret_tooling::sha256(&serde_json::to_vec(&(
        uris.iter().map(AssetUri::as_str).collect::<Vec<_>>(),
        files.resolution_digest(),
        inputs,
        evidence.digest(files),
    ))?);
    Ok((report, digest))
}

fn inspect_package(
    package: ProjectCompilation,
    catalog: &ProjectCatalog,
    provider: &mut dyn AssetProvider,
    uris: &[AssetUri],
    entry: Option<&str>,
    schema: bool,
    policy: Option<&SandboxPolicy>,
) -> CliResult<Report> {
    let mut diagnostics = project_diagnostics(&package, provider.package_roots(), catalog);
    let read: BTreeSet<_> = package.sources.values().map(Source::uri).collect();
    for uri in uris.iter().filter(|uri| {
        uri.rel_path().ends_with(".fret")
            && !read.contains(uri.as_str())
            && package.export_source(uri).is_none()
            && !package.matches_entry(uri)
    }) {
        match provider.fetch(uri.as_str()) {
            AssetStatus::Ready { bytes, .. } => {
                diagnostics.extend(syntax_diagnostics(
                    uri.as_str(),
                    bytes.as_ref(),
                    catalog.descriptors(),
                ));
            }
            _ => diagnostics.push(Diagnostic::unresolved(
                uri.as_str(),
                "requested source was not read by the package compiler and could not be loaded",
            )),
        }
    }
    limit_package_warnings(&mut diagnostics, uris);
    let mut schema =
        schema.then(|| ProjectSchema::with_catalog(catalog.tags(), catalog.descriptors()));
    if let Some(policy) = policy {
        diagnostics.extend(fret_tooling::sandbox::preflight_sources(
            package.sources.values().cloned(),
            catalog.tags(),
            policy,
        ));
    }
    if !diagnostics
        .iter()
        .any(|item| item.severity == Severity::Error)
    {
        let needs_manifest = schema.is_some() || entry.is_some() || policy.is_some();
        let result = package.blueprint().and_then(|blueprint| {
            blueprint
                .map(|blueprint| {
                    let compiled = blueprint.compile(catalog.tags())?;
                    let manifest = needs_manifest
                        .then(|| {
                            entry.map_or_else(
                                || compiled.manifest_all(),
                                |name| compiled.manifest(name),
                            )
                        })
                        .transpose()?;
                    Ok((compiled, manifest))
                })
                .transpose()
        });
        match result {
            Ok(Some((compiled, manifest))) => {
                if let (Some(schema), Some(manifest)) = (&mut schema, manifest) {
                    schema.add(compiled.documents(), &manifest);
                }
            }
            Ok(None) => {
                if let Some(schema) = &mut schema {
                    for source in package.sources.values() {
                        schema.add_source(source.uri(), source.text())?;
                    }
                }
            }
            Err(error) => diagnostics.extend(check_error_with_file_uris(
                &error,
                "fret.toml",
                &package.source_uris(),
            )),
        }
    }
    sort_diagnostics(&mut diagnostics);
    Ok(Report {
        diagnostics,
        schema,
    })
}

pub(super) fn project_diagnostics(
    package: &ProjectCompilation,
    roots: &PackageRoots,
    catalog: &ProjectCatalog,
) -> Vec<Diagnostic> {
    let paths: BTreeMap<_, _> = package
        .sources
        .iter()
        .map(|(path, source)| (source.uri(), path))
        .collect();
    let mut diagnostics = inspect_sources(
        package
            .sources
            .values()
            .map(|source| (source.uri(), source.text().as_bytes())),
        roots,
        catalog.descriptors(),
        |uri, authored| {
            let target = package.import_target(paths.get(uri)?, authored)?;
            Some(target.uri().to_owned())
        },
    );
    let compiler = distinct_compiler_diagnostics(&diagnostics, package.diagnostics.clone());
    diagnostics.extend(compiler);
    sort_diagnostics(&mut diagnostics);
    diagnostics
}

fn inspect_sources_with_policy(
    provider: &mut dyn AssetProvider,
    uris: &[AssetUri],
    project: bool,
    catalog: &ProjectCatalog,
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
            catalog,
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
                diagnostics.extend(assets.source_diagnostics());
            }
            Err(error) => {
                let compiler = assets.recover(&error, uri);
                let source = assets.source_diagnostics();
                diagnostics.extend(distinct_compiler_diagnostics(&source, compiler));
                diagnostics.extend(source);
            }
        }
    }
    let tags = catalog.tags();
    let mut schema = schema.then(|| ProjectSchema::with_catalog(tags, catalog.descriptors()));
    let mut entry_found = entry.is_none();
    for (uri, blueprint) in &candidates {
        if let Some(policy) = policy {
            diagnostics.extend(fret_tooling::sandbox::preflight(
                blueprint, tags, policy, uri,
            ));
        }
        let (compiled, items) = inspect_blueprint(blueprint, provider, catalog);
        diagnostics.extend(items);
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
    if !entry_found
        && !diagnostics
            .iter()
            .any(|item| item.severity == Severity::Error)
        && let Some(entry) = entry
    {
        let uri = uris.first().map_or("<entry>", AssetUri::as_str);
        diagnostics.push(Diagnostic::unresolved(
            uri,
            format!("unknown component `{entry}`"),
        ));
    }
    limit_package_warnings(&mut diagnostics, uris);
    sort_diagnostics(&mut diagnostics);
    Ok(Report {
        diagnostics,
        schema,
    })
}

// Dependency errors apply to every consumer; warnings belong to the explicitly checked packages.
fn limit_package_warnings(diagnostics: &mut Vec<Diagnostic>, uris: &[AssetUri]) {
    let target_packages: BTreeSet<_> = uris.iter().filter_map(AssetUri::package_id).collect();
    diagnostics.retain(|item| {
        item.severity == Severity::Error
            || !item.uri.starts_with('@')
            || AssetUri::new(&item.uri).ok().is_none_or(|uri| {
                uri.package_id()
                    .is_none_or(|package| target_packages.contains(package))
            })
    });
}

fn sort_diagnostics(diagnostics: &mut Vec<Diagnostic>) {
    diagnostics.sort_by(|a, b| {
        (&a.uri, a.span, a.severity, a.code, &a.message)
            .cmp(&(&b.uri, b.span, b.severity, b.code, &b.message))
    });
    diagnostics.dedup();
}

pub(super) fn load_diagnostics(
    error: &BlueprintError,
    uri: &AssetUri,
    catalog: &ProjectCatalog,
) -> Vec<Diagnostic> {
    let diagnostics = load_syntax_diagnostics(error, uri, catalog.descriptors());
    if diagnostics.is_empty() {
        check_error(error, uri.as_str(), catalog.tags())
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
    catalog: &'a ProjectCatalog,
    fetched: BTreeMap<String, AssetStatus>,
    recovery: Option<SyntaxRecovery>,
}

struct SyntaxRecovery {
    damaged: BTreeSet<String>,
    diagnostics: Vec<Diagnostic>,
}

impl CheckAssets<'_> {
    fn source_diagnostics(&self) -> Vec<Diagnostic> {
        let sources = self
            .fetched
            .iter()
            .filter_map(|(uri, status)| match status {
                AssetStatus::Ready { bytes, .. } => Some((uri.as_str(), bytes.as_ref())),
                _ => None,
            });
        inspect_sources(
            sources,
            self.package_roots(),
            self.catalog.descriptors(),
            |_, _| None,
        )
    }

    fn recover(&mut self, error: &BlueprintError, uri: &AssetUri) -> Vec<Diagnostic> {
        let diagnostics = load_syntax_diagnostics(error, uri, self.catalog.descriptors());
        if diagnostics.is_empty() {
            return check_error(error, uri.as_str(), self.catalog.tags());
        }
        self.recovery = Some(SyntaxRecovery {
            damaged: diagnostics.iter().map(|item| item.uri.clone()).collect(),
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
            Err(error) => {
                diagnostics.extend(check_error(&error, uri.as_str(), self.catalog.tags()))
            }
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
            let diagnostics = syntax_diagnostics(uri, bytes.as_ref(), self.catalog.descriptors());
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
    catalog: &ProjectCatalog,
) -> (Option<std::sync::Arc<CompiledModule>>, Vec<Diagnostic>) {
    let (compiled, compiler) = check_blueprint(blueprint, provider, catalog.tags());
    (
        compiled,
        merge_source_diagnostics(
            blueprint,
            provider.package_roots(),
            catalog.descriptors(),
            compiler,
        ),
    )
}

fn merge_source_diagnostics(
    blueprint: &UiBlueprint,
    roots: &PackageRoots,
    catalog: &DescriptorCatalog,
    compiler: Vec<Diagnostic>,
) -> Vec<Diagnostic> {
    let sources = blueprint.source_snapshots.iter().map(|snapshot| {
        (
            snapshot.uri().map_or("<source>", AssetUri::as_str),
            snapshot.bytes(),
        )
    });
    let mut diagnostics = inspect_sources(sources, roots, catalog, |_, _| None);
    let compiler = distinct_compiler_diagnostics(&diagnostics, compiler);
    diagnostics.extend(compiler);
    diagnostics
}

fn inspect_sources<'a>(
    sources: impl Iterator<Item = (&'a str, &'a [u8])>,
    roots: &PackageRoots,
    catalog: &DescriptorCatalog,
    resolve: impl Fn(&str, &str) -> Option<String>,
) -> Vec<Diagnostic> {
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
                    if let Some(target) = resolve(index.uri(), &import.path) {
                        return Some((import.path.clone(), target));
                    }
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
        let scope = TagScope::for_document(projection.index, catalog, |path| {
            AssetUri::new(projection.imports.get(path)?).ok()
        });
        let items = projection_diagnostics(projection, &projections, catalog, &scope);
        diagnostics.extend(convert_source_diagnostics(projection.index, bytes, items));
        diagnostics.extend(deprecation_diagnostics(projection, &projections));
    }
    diagnostics
}

fn fix(
    files: &Files,
    provider: &mut dyn AssetProvider,
    uris: &[AssetUri],
    project: bool,
    entry: Option<&str>,
    options: &Options,
    resolve: impl Fn() -> CliResult<(Files, Vec<AssetUri>, bool)>,
) -> CliResult<Report> {
    let pinned = files.fix_root(uris);
    let root = pinned.path();
    let mut originals = BTreeMap::new();
    let mut overlay = BTreeMap::<String, Source>::new();
    let mut applied = BTreeSet::new();
    let mut original_report = None;
    let policy = options.policy();
    let inspection = Inspection {
        project,
        entry,
        schema: options.schema_output.is_some(),
        policy: policy.as_ref(),
    };
    let (report, digest) = loop {
        let (report, digest) = inspect_target(files, provider, uris, inspection, &overlay)?;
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
            break (report, digest);
        }
        if original_report.is_none() {
            original_report = Some(report);
        }
    };
    let writes = overlay
        .iter()
        .filter_map(|(uri, edited)| {
            let (path, original) = originals.remove(uri)?;
            (original != *edited).then(|| Write {
                path,
                before: Some(original.text().as_bytes().to_vec()),
                after: edited.text().as_bytes().to_vec(),
            })
        })
        .collect::<Vec<_>>();
    if !writes.is_empty() {
        let verify = |overlay: &BTreeMap<String, Source>| -> CliResult<()> {
            let (fresh, uris, project) = resolve()?;
            let mut provider = fresh.provider()?;
            let (_, actual) = inspect_target(
                &fresh,
                &mut *provider,
                &uris,
                Inspection {
                    project,
                    ..inspection
                },
                overlay,
            )?;
            if actual != digest {
                return Err("check inputs changed before fixes could be published".into());
            }
            Ok(())
        };
        let transaction_root = if pinned.path().starts_with(files.root()) {
            files.pinned_root()
        } else {
            pinned
        };
        crate::transaction::publish_checked(
            transaction_root,
            writes,
            || verify(&overlay),
            || verify(&BTreeMap::new()),
        )?;
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use std::{cell::Cell, fs};

    use super::*;

    #[test]
    fn fixes_roll_back_if_the_final_compiler_read_set_changes() {
        for recheck in [1, 2] {
            let temp = tempfile::tempdir().unwrap();
            let root = temp.path();
            let source = root.join("src/main.fret");
            let dependency = root.join("src/panel.fret");
            let original = "@fret(1)\nimport \"./panel.fret\" as panel\nexport component Main() { row(opacit: 0.7) { panel::Panel() } }\n";
            let panel = "@fret(1)\nexport component Panel() { row(w: 20dp) }\n";
            fs::create_dir(root.join("src")).unwrap();
            fs::write(root.join("fret.toml"), "[package]\nname = 'app'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n").unwrap();
            fs::write(&source, original).unwrap();
            fs::write(&dependency, panel).unwrap();
            let sources = Sources::default();
            let (mut files, path) = sources.resolve(&source).unwrap();
            let (uris, project) = files.project_uris(&path).unwrap();
            let mut provider = files.provider().unwrap();
            let checks = Cell::new(0);
            let error = fix(
                &files,
                &mut *provider,
                &uris,
                project,
                None,
                &Options::default(),
                || {
                    checks.set(checks.get() + 1);
                    if checks.get() == recheck {
                        fs::write(&dependency, panel.replace("20dp", "40dp"))?;
                    }
                    let (mut fresh, path) = sources.resolve(&source)?;
                    let (uris, project) = fresh.project_uris(&path)?;
                    Ok((fresh, uris, project))
                },
            )
            .unwrap_err();
            assert!(
                error.to_string().contains("check inputs changed"),
                "{error}"
            );
            assert_eq!(fs::read_to_string(&source).unwrap(), original);
            assert_eq!(
                fs::read_to_string(&dependency).unwrap(),
                panel.replace("20dp", "40dp")
            );
        }
    }
}
