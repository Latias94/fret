pub(crate) mod native;
mod receipt;

use std::{
    collections::BTreeSet,
    env,
    ffi::OsString,
    io::{self, Write as _},
    path::PathBuf,
};

use fret_tooling::{
    registry_lock::read_package_mappings,
    sha256,
    upgrade::{
        self, FileDrift, FileUpgrade, InputSide, ProjectionSnapshot, ProjectionSource,
        UpgradeConflict, UpgradeFs, UpgradeState,
    },
};
use native::NativeUpgradeFs;
use serde::Serialize;

use crate::{
    CliResult,
    add::InstalledRegistry,
    files::{PinnedDirectory, Sources},
    next, set_once, utf8,
};

pub(super) const DIFF_USAGE: &str =
    "Usage: fret diff <imported-recipe> [--from <source>] [--root <dir>] [--catalog <path>] [--format human|json]
Omit --from to compare local files against the pinned registry projection.";
pub(super) const USAGE: &str = "Usage: fret upgrade <imported-recipe> [--plan|--apply|--rollback] \
[--from <source>] [--root <dir>] [--catalog <path>] [--format human|json]
Plan is the default. Rollback restores the last applied upgrade if its published state is unchanged.";

#[derive(Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Action {
    Diff,
    Plan,
    Apply,
    Rollback,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Different,
    Planned,
    Applied,
    RolledBack,
    NoOp,
    Conflict,
    Failed,
}

struct Options {
    action: Action,
    recipe: String,
    root: PathBuf,
    catalog: Option<PathBuf>,
    from: Option<String>,
    json: bool,
}

#[derive(Serialize)]
struct Report {
    action: Action,
    status: Status,
    package: String,
    directory: Option<String>,
    candidate_directory: Option<String>,
    before: Option<ProjectionSource>,
    upstream: Option<ProjectionSource>,
    local_drift: Vec<FileDrift>,
    files: Vec<FileUpgrade>,
    conflicts: Vec<Conflict>,
    error: Option<String>,
}

#[derive(Serialize)]
struct Conflict {
    path: String,
    #[serde(flatten)]
    detail: UpgradeConflict,
}

pub(super) fn diff_run(args: impl Iterator<Item = OsString>) -> CliResult<bool> {
    dispatch(args, true)
}

pub(super) fn run(args: impl Iterator<Item = OsString>) -> CliResult<bool> {
    dispatch(args, false)
}

fn dispatch(mut args: impl Iterator<Item = OsString>, diff: bool) -> CliResult<bool> {
    let usage = if diff { DIFF_USAGE } else { USAGE };
    let mut recipe = None;
    let mut action = None;
    let mut from = None;
    let mut root = None;
    let mut catalog = None;
    let mut json = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-h" | "--help") => {
                println!("{usage}");
                return Ok(true);
            }
            Some(flag @ ("--plan" | "--apply" | "--rollback")) if !diff => {
                let selected = match flag {
                    "--plan" => Action::Plan,
                    "--apply" => Action::Apply,
                    _ => Action::Rollback,
                };
                set_once(&mut action, selected, "upgrade action")?;
            }
            Some("--from") => set_once(&mut from, utf8(next(&mut args, &arg)?)?, "--from")?,
            Some("--root") => set_once(&mut root, PathBuf::from(next(&mut args, &arg)?), "--root")?,
            Some("--catalog") => set_once(
                &mut catalog,
                PathBuf::from(next(&mut args, &arg)?),
                "--catalog",
            )?,
            Some("--format") => {
                let value = next(&mut args, &arg)?;
                let selected = match value.to_str() {
                    Some("human") => false,
                    Some("json") => true,
                    _ => return Err("expected --format human or json".into()),
                };
                set_once(&mut json, selected, "--format")?;
            }
            Some(flag) if flag.starts_with('-') => {
                return Err(format!("unknown option {flag:?}\n{usage}").into());
            }
            _ => set_once(&mut recipe, utf8(arg)?, "imported recipe")?,
        }
    }
    let action = action.unwrap_or(if diff { Action::Diff } else { Action::Plan });
    if action == Action::Rollback && from.is_some() {
        return Err("--rollback restores a receipt and does not take --from".into());
    }
    let options = Options {
        action,
        recipe: recipe.ok_or(usage)?,
        root: root.map_or_else(env::current_dir, Ok)?,
        catalog,
        from,
        json: json.unwrap_or_default(),
    };
    let mut report = Report {
        action,
        status: Status::Failed,
        package: options.recipe.clone(),
        directory: None,
        candidate_directory: None,
        before: None,
        upstream: None,
        local_drift: Vec::new(),
        files: Vec::new(),
        conflicts: Vec::new(),
        error: None,
    };
    match execute(&options, &mut report) {
        Ok(status) => report.status = status,
        Err(error) if options.json => report.error = Some(error.to_string()),
        Err(error) => return Err(error),
    }
    let mut stdout = io::stdout().lock();
    if options.json {
        serde_json::to_writer_pretty(&mut stdout, &report)?;
        writeln!(stdout)?;
    } else {
        report.human(&mut stdout)?;
    }
    Ok(!matches!(report.status, Status::Conflict | Status::Failed))
}

fn execute(options: &Options, report: &mut Report) -> CliResult<Status> {
    let root = PinnedDirectory::new(&options.root)?;
    if matches!(options.action, Action::Apply | Action::Rollback) {
        crate::transaction::recover(&root)?;
    }
    let registry = InstalledRegistry::read(&root)?;
    let package = registry.package(&options.recipe)?;
    let (current, snapshot) = registry.read_import(&root, package)?;
    report.package = package.to_owned();
    report.directory = Some(registry.directory(package).to_owned());
    report.before = Some(snapshot.source.clone());

    if options.action == Action::Diff && options.from.is_none() {
        return local_diff(&current, &snapshot, report);
    }

    let mut disk = NativeUpgradeFs::new(root.path(), package)?;
    if options.action == Action::Rollback {
        let receipt = receipt::Location::new(&root, package, &current.lock)?.read(&current)?;
        root.verify()?;
        upgrade::rollback(&mut disk, &receipt)?;
        root.verify()?;
        let restored = disk.read()?;
        report.candidate_directory = read_package_mappings(&restored.lock)?.remove(package);
        return Ok(if current == restored {
            Status::NoOp
        } else {
            Status::RolledBack
        });
    }

    let project_sources = Sources {
        pinned_root: Some(root.clone()),
        catalog: options.catalog.clone(),
        ..Sources::default()
    };
    let target = PathBuf::from(format!("{package}/fret.toml"));
    let (project, _) = project_sources.resolve(&target)?;
    let catalog = project.catalog();
    let (source, files) = registry.upstream(&root, package, options.from.as_deref(), catalog)?;
    let mut plan = upgrade::plan(&current, &source, &files)?;
    report.upstream = Some(source.clone());
    report.candidate_directory = read_package_mappings(&plan.candidate().lock)?.remove(package);
    if options.action == Action::Diff && plan.is_empty() {
        return local_diff(&current, &snapshot, report);
    }
    report.local_drift = plan.local_drift().to_vec();
    report.files = plan.files().to_vec();
    report.conflicts = plan
        .conflicts()
        .map(|(path, conflict)| Conflict {
            path: path.to_owned(),
            detail: conflict.clone(),
        })
        .collect();
    if !report.conflicts.is_empty() {
        return Ok(Status::Conflict);
    }
    if plan.is_empty() {
        return Ok(Status::NoOp);
    }
    InstalledRegistry::validate_candidate(&plan.candidate().lock)?;
    let candidate_digest =
        |staged: &upgrade::FileTree, validate| -> Result<String, upgrade::UpgradeError> {
            let validation_error =
                |error: Box<dyn std::error::Error>| upgrade::UpgradeError::Validation {
                    path: source.entry.clone(),
                    message: error.to_string(),
                };
            let (fresh, _) = project_sources.resolve(&target).map_err(validation_error)?;
            let packages = crate::add::package_roots(&root).map_err(validation_error)?;
            let compiled = crate::files::installed::compile(
                package,
                packages
                    .iter()
                    .map(|(name, directory)| (name.as_str(), directory)),
                Some(staged),
            );
            let candidate_catalog = if options.catalog.is_none() {
                fret_tooling::catalog::ProjectCatalog::load(
                    Some(std::path::Path::new("fret.toml")),
                    None,
                    |path| {
                        let name = path.to_str().ok_or(io::ErrorKind::InvalidInput)?;
                        let bytes = staged.get(name).ok_or(io::ErrorKind::NotFound)?;
                        String::from_utf8(bytes.clone()).map_err(io::Error::other)
                    },
                )
                .map_err(|error| validation_error(error.into()))?
            } else {
                fresh.catalog().clone()
            };
            let digest = compiled
                .as_ref()
                .map_or_else(String::new, |project| project.input_digest());
            if validate {
                let roots = fret_data::asset::PackageRoots::new();
                if let Some(compiled) = &compiled
                    && let Some(error) =
                        crate::check::project_diagnostics(compiled, &roots, &candidate_catalog)
                            .into_iter()
                            .find(|item| item.severity == fret_tooling::Severity::Error)
                {
                    return Err(upgrade::UpgradeError::Validation {
                        path: error.uri.clone(),
                        message: error.compact(),
                    });
                }
                upgrade::validate_compilation(&source, compiled)?;
            }
            Ok(sha256(
                format!(
                    "{}{digest}{}",
                    fresh.resolution_digest(),
                    candidate_catalog.digest().unwrap_or_default()
                )
                .as_bytes(),
            ))
        };
    if options.action != Action::Diff {
        plan.pin_inputs(candidate_digest(
            &plan.candidate().files,
            options.action == Action::Apply,
        )?);
    }
    match options.action {
        Action::Diff => Ok(Status::Different),
        Action::Plan => Ok(Status::Planned),
        Action::Apply => {
            let location = receipt::Location::new(&root, package, &plan.candidate().lock)?;
            let candidate = &plan;
            let mut disk = NativeUpgradeFs::new(root.path(), package)?;
            disk.before_activate(|| {
                location
                    .save(location.stage().map_err(upgrade_io)?, &candidate.receipt()?)
                    .map_err(upgrade_io)?;
                candidate.verify_inputs(&candidate_digest(&candidate.candidate().files, true)?)
            });
            let Some(_) = upgrade::apply_checked(&mut disk, &plan, |_, staged| {
                plan.verify_inputs(&candidate_digest(staged, true)?)
            })?
            else {
                return Ok(Status::NoOp);
            };
            Ok(Status::Applied)
        }
        Action::Rollback => unreachable!(),
    }
}

fn upgrade_io(error: Box<dyn std::error::Error>) -> upgrade::UpgradeError {
    io::Error::other(error.to_string()).into()
}

fn local_diff(
    current: &UpgradeState,
    snapshot: &ProjectionSnapshot,
    report: &mut Report,
) -> CliResult<Status> {
    let paths: BTreeSet<_> = snapshot
        .installed_files
        .keys()
        .chain(current.base.keys())
        .chain(current.files.keys())
        .collect();
    for path in paths {
        let base = current.base.get(path);
        let local = current.files.get(path);
        let installed = snapshot.installed_files.get(path);
        let local_sha256 = local.map(|bytes| sha256(bytes));
        if installed != local_sha256.as_ref() {
            report.local_drift.push(FileDrift {
                path: path.clone(),
                installed_sha256: installed.cloned(),
                local_sha256: local_sha256.clone(),
            });
        }
        if base == local {
            continue;
        }
        let changes = if path
            .rsplit_once('.')
            .is_some_and(|(_, extension)| extension.eq_ignore_ascii_case("fret"))
        {
            let base = fret_text(path, base.map(Vec::as_slice))?;
            let local = fret_text(path, local.map(Vec::as_slice))?;
            upgrade::diff(base, local).map_err(|mut error| {
                if error.side == InputSide::Upstream {
                    error.side = InputSide::Local;
                }
                format!("{path}: {error}")
            })?
        } else {
            Vec::new()
        };
        report.files.push(FileUpgrade {
            path: path.clone(),
            base_sha256: snapshot
                .base_files
                .get(path)
                .map(|file| file.sha256.clone()),
            before_sha256: local_sha256.clone(),
            upstream_sha256: None,
            after_sha256: local_sha256,
            local_changes: changes,
            upstream_changes: Vec::new(),
            conflicts: Vec::new(),
        });
    }
    Ok(if report.files.is_empty() {
        Status::NoOp
    } else {
        Status::Different
    })
}

fn fret_text<'a>(path: &str, bytes: Option<&'a [u8]>) -> CliResult<&'a str> {
    Ok(std::str::from_utf8(bytes.unwrap_or(b"@fret(1)\n"))
        .map_err(|error| format!("{path}: {error}"))?)
}

impl Report {
    fn human(&self, output: &mut impl io::Write) -> io::Result<()> {
        let status = match self.status {
            Status::Different => "Differences",
            Status::Planned => "Upgrade planned",
            Status::Applied => "Upgraded",
            Status::RolledBack => "Rolled back",
            Status::NoOp => "No changes needed",
            Status::Conflict => "Unresolved conflicts",
            Status::Failed => "Failed",
        };
        write!(output, "{status} for {}", self.package)?;
        if let Some(source) = &self.before {
            write!(output, " ({})", source.version)?;
        }
        if let Some(source) = &self.upstream {
            write!(output, " -> {}", source.version)?;
        }
        writeln!(output)?;
        for file in &self.files {
            writeln!(output, "  {}", file.path)?;
            for (side, changes) in [
                ("local", &file.local_changes),
                ("upstream", &file.upstream_changes),
            ] {
                for change in changes {
                    writeln!(
                        output,
                        "    {side} {:?} {}",
                        change.kind,
                        change.address.join("/")
                    )?;
                }
            }
        }
        if self.files.is_empty() {
            for drift in &self.local_drift {
                writeln!(output, "  local drift in {}", drift.path)?;
            }
        }
        for conflict in &self.conflicts {
            writeln!(
                output,
                "  conflict {:?} at {} {}",
                conflict.detail.kind,
                conflict.path,
                conflict.detail.address.join("/")
            )?;
        }
        Ok(())
    }
}
