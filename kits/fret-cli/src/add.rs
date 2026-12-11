mod blueprints;
mod path;
mod projections;
mod registry;
mod source;

use std::{
    collections::BTreeMap,
    env,
    ffi::OsString,
    io::{self, Write as _},
    path::{Path, PathBuf},
};

use fret_tooling::{
    registry_lock::{
        FRET_LOCK_FILE, FRET_LOCK_SCHEMA_VERSION, read_package_mappings, read_projection_hashes,
    },
    sha256,
};
use serde::{Deserialize, Serialize};

use self::{
    path::{
        MAX_ASSET_BYTES, MAX_JSON_BYTES, join, package_path, portable_path, read_file,
        relative_output,
    },
    projections::{capture, generation_directory, package_tree, projection_source, read_import},
    registry::{Recipe, valid_digest},
    source::{CommandTransport, Origin, Transport},
};
use super::{
    CliResult,
    files::{PinnedDirectory, Sources},
    next, set_once,
    transaction::{Write, publish_checked},
    utf8,
};

pub(super) use projections::{InstalledRegistry, STORE as UPGRADE_STORE};

pub(super) const USAGE: &str = "Usage: fret add <recipe> [--from <source>] [--mode copy|import] \
[--root <dir>] [--dest <dir>] [--catalog <path>] [--force]
Sources are a local manifest or directory containing fret-registry.json, an HTTPS manifest URL,
or git+https://<repo>[#<ref>]. Omit --from to use the embedded catalog.
Package directories are <dest>/<org>/<pkg>. The defaults are ui for copy and .fret/packages for import.";

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct AddOptions {
    pub recipe: String,
    pub from: Option<String>,
    #[serde(default)]
    pub mode: AddMode,
    pub dest: Option<PathBuf>,
    #[serde(default)]
    pub force: bool,
    #[serde(skip)]
    pub catalog: Option<PathBuf>,
}

#[derive(Clone, Copy, Debug, Default, Deserialize, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub(super) enum AddMode {
    #[default]
    Copy,
    Import,
}

impl AddMode {
    fn default_destination(self) -> &'static Path {
        Path::new(match self {
            Self::Copy => "ui",
            Self::Import => ".fret/packages",
        })
    }
}

#[derive(Debug, Serialize)]
pub(super) struct AddReport {
    recipe: String,
    mode: AddMode,
    entry: String,
    lock: String,
    lock_changed: bool,
    packages: BTreeMap<String, String>,
    written: Vec<String>,
    unchanged: Vec<String>,
    preserved: Vec<String>,
}

pub(super) fn run(mut args: impl Iterator<Item = OsString>) -> CliResult<bool> {
    let mut recipe = None;
    let mut from = None;
    let mut mode = None;
    let mut root = None;
    let mut dest = None;
    let mut force = false;
    let mut catalog = None;
    while let Some(arg) = args.next() {
        match arg.to_str() {
            Some("-h" | "--help") => {
                println!(
                    "{USAGE}\n{FRET_LOCK_FILE} records installed packages at the workspace root.\nTo migrate an older custom lock file, move it to {FRET_LOCK_FILE} at the workspace root."
                );
                return Ok(true);
            }
            Some("--force") => force = true,
            Some("--from") => set_once(&mut from, utf8(next(&mut args, &arg)?)?, "--from")?,
            Some("--mode") => {
                let value = next(&mut args, &arg)?;
                let selected = match value.to_str() {
                    Some("copy") => AddMode::Copy,
                    Some("import") => AddMode::Import,
                    _ => return Err("expected --mode copy or --mode import".into()),
                };
                set_once(&mut mode, selected, "--mode")?;
            }
            Some("--root") => set_once(&mut root, PathBuf::from(next(&mut args, &arg)?), "--root")?,
            Some("--catalog") => set_once(
                &mut catalog,
                PathBuf::from(next(&mut args, &arg)?),
                "--catalog",
            )?,
            Some("--dest") => set_once(&mut dest, PathBuf::from(next(&mut args, &arg)?), "--dest")?,
            Some("--lock" | "-o" | "--output" | "--out") => {
                return Err(format!(
                    "{arg:?} is no longer supported by fret add. Omit it to use {FRET_LOCK_FILE} at the workspace root."
                )
                .into());
            }
            Some(flag) if flag.starts_with('-') => {
                return Err(format!("unknown option {flag:?}").into());
            }
            _ => set_once(&mut recipe, utf8(arg)?, "recipe")?,
        }
    }
    let root = match root {
        Some(root) => root,
        None => env::current_dir()?,
    };
    let report = install_with(
        &root,
        &AddOptions {
            recipe: recipe.ok_or(USAGE)?,
            from,
            mode: mode.unwrap_or_default(),
            dest,
            force,
            catalog,
        },
        &CommandTransport,
    )?;
    let mut stdout = io::stdout().lock();
    serde_json::to_writer_pretty(&mut stdout, &report)?;
    writeln!(stdout)?;
    Ok(true)
}

pub(super) fn install_scoped(root: &PinnedDirectory, options: &AddOptions) -> CliResult<AddReport> {
    install_in(root, root.path(), options, &CommandTransport, true)
}

/// Discovers the package directories registered by the canonical lock.
pub(super) fn package_roots(
    root: &PinnedDirectory,
) -> CliResult<BTreeMap<String, PinnedDirectory>> {
    package_roots_from_lock(root, read_lock(root)?.as_deref())
}

pub(super) fn package_roots_from_lock(
    root: &PinnedDirectory,
    lock: Option<&[u8]>,
) -> CliResult<BTreeMap<String, PinnedDirectory>> {
    let mappings = lock
        .map(read_package_mappings)
        .transpose()?
        .unwrap_or_default();
    let packages = mappings
        .into_iter()
        .map(|(package, directory)| {
            let path = path::existing_directory(root.path(), &directory)?;
            let pinned = PinnedDirectory::new(&path)?;
            if pinned.path() != path || !path.starts_with(root.path()) || path == root.path() {
                return Err(format!(
                    "{directory}: installed package directory is outside the workspace"
                )
                .into());
            }
            Ok((package, pinned))
        })
        .collect::<CliResult<_>>()?;
    root.verify()?;
    Ok(packages)
}

fn install_with(
    root: &Path,
    options: &AddOptions,
    transport: &dyn Transport,
) -> CliResult<AddReport> {
    let absolute_root = std::path::absolute(root)?;
    install_in(
        &PinnedDirectory::new(root)?,
        &absolute_root,
        options,
        transport,
        false,
    )
}

fn install_in(
    workspace: &PinnedDirectory,
    absolute_root: &Path,
    options: &AddOptions,
    transport: &dyn Transport,
    restrict_local: bool,
) -> CliResult<AddReport> {
    workspace.verify()?;
    crate::transaction::recover(workspace)?;
    let root = workspace.path();
    let sources = Sources {
        root: Some(root.to_owned()),
        pinned_root: restrict_local.then(|| workspace.clone()),
        catalog: options.catalog.clone(),
        ..Sources::default()
    };
    let (files, _) = sources.resolve(root)?;
    let catalog = files.catalog();
    let dest = relative_output(
        root,
        absolute_root,
        options
            .dest
            .as_deref()
            .unwrap_or_else(|| options.mode.default_destination()),
    )?;
    let (mut lock, lock_before) = RegistryLock::read(workspace)?;
    let previous = lock.validated_index()?;

    let mut resolution = registry::resolve(
        workspace,
        &options.recipe,
        options.from.as_deref(),
        transport,
        restrict_local,
    )?;
    let selected = resolution
        .recipes
        .iter()
        .find(|recipe| recipe.id == resolution.selected)
        .ok_or("missing selected registry recipe")?;
    let entry_uri = match options.mode {
        AddMode::Copy => join(&join(&dest, package_path(&selected.id)?), &selected.entry),
        AddMode::Import => format!("{}/{}", selected.id, selected.entry),
    };
    let mut project = blueprints::project(&mut resolution, &dest, catalog)?;
    let mut active_files = BTreeMap::new();
    let mut captures = Vec::new();
    if options.mode == AddMode::Import {
        for recipe in &resolution.recipes {
            let directory = join(&dest, package_path(&recipe.id)?);
            let base = package_tree(recipe, &directory, &project.files)?;
            if let Some(active) = previous.packages.get(&recipe.id)
                && lock.install_projections.contains_key(&recipe.id)
            {
                if previous.nominal_packages.get(&recipe.id) != Some(&directory) {
                    return Err(format!(
                        "{} already maps to {active}; choose a common --dest",
                        recipe.id
                    )
                    .into());
                }
                let (state, snapshot) = read_import(
                    workspace,
                    &recipe.id,
                    lock_before.as_deref().ok_or("missing registry lock")?,
                )?;
                if state.base != base
                    || snapshot.source.version != recipe.version
                    || snapshot.source.entry != recipe.entry
                {
                    return Err(format!(
                        "{} has a different installed projection; use fret upgrade",
                        recipe.id
                    )
                    .into());
                }
                for asset in &recipe.files {
                    active_files.insert(
                        join(&directory, &asset.path),
                        (
                            join(active, &asset.path),
                            snapshot.installed_files.contains_key(&asset.path),
                        ),
                    );
                }
            } else {
                captures.push((
                    projection_source(recipe, &resolution.origin)?,
                    base,
                    directory,
                ));
            }
        }
    }
    let capturing = !captures.is_empty();
    let record = LockedInstall {
        recipe: resolution.selected,
        mode: options.mode,
        dest,
        entry: entry_uri,
        source: resolution.origin,
        recipes: resolution.recipes,
        files: project
            .files
            .iter()
            .map(|(path, bytes)| (path.clone(), sha256(bytes)))
            .collect(),
    };
    let mut report = AddReport {
        recipe: record.recipe.clone(),
        mode: record.mode,
        entry: record.entry.clone(),
        lock: FRET_LOCK_FILE.to_owned(),
        lock_changed: false,
        packages: BTreeMap::new(),
        written: Vec::new(),
        unchanged: Vec::new(),
        preserved: Vec::new(),
    };
    let existing = lock.installs.iter().find(|item| item.same_install(&record));
    let reuse_record = record.mode == AddMode::Import
        && !capturing
        && existing.is_some_and(|item| {
            item.recipes
                .iter()
                .map(|recipe| &recipe.id)
                .eq(record.recipes.iter().map(|recipe| &recipe.id))
        });
    if !reuse_record {
        lock.installs
            .retain(|previous| !previous.same_install(&record));
        lock.installs.push(record);
    }
    lock.installs.sort_by(|left, right| {
        (left.mode, &left.dest, &left.recipe).cmp(&(right.mode, &right.dest, &right.recipe))
    });
    let next = lock.index()?;
    lock.packages
        .retain(|package, _| !previous.packages.contains_key(package));
    for (package, directory) in &next.packages {
        if let Some(manual) = lock.packages.insert(package.clone(), directory.clone())
            && manual != *directory
        {
            return Err(
                format!("{package} already maps to {manual}; choose a common --dest").into(),
            );
        }
    }
    lock.validated_index()?;
    report.packages.clone_from(&lock.packages);

    let output_path = |path: &str| {
        active_files
            .get(path)
            .map_or_else(|| path.to_owned(), |(active, _)| active.clone())
    };
    let mut pending = Vec::new();
    let mut omitted = Vec::new();
    for (path, after) in &mut project.files {
        workspace.verify()?;
        let output = output_path(path);
        let baseline = previous.files.get(path);
        match read_file(root, &output, MAX_ASSET_BYTES)? {
            Some(before) if before == *after => report.unchanged.push(output),
            None if !options.force
                && active_files
                    .get(path)
                    .is_some_and(|(_, installed)| !installed) =>
            {
                omitted.push(path.clone());
                report.preserved.push(output);
            }
            Some(before)
                if !options.force && baseline.is_none_or(|sha| sha256(&before) != *sha) =>
            {
                if !active_files.contains_key(path)
                    && (baseline.is_none() || baseline != next.files.get(path))
                {
                    return Err(
                        format!("{output} has local changes; use --force to overwrite it").into(),
                    );
                }
                *after = before;
                report.preserved.push(output);
            }
            before => {
                pending.push((path.clone(), output.clone(), before));
                report.written.push(output);
            }
        }
    }
    for path in &omitted {
        project.omit(path);
    }
    if !report.preserved.is_empty() {
        project
            .validate(catalog)
            .map_err(|error| format!("install with preserved local edits is invalid: {error}"))?;
    }
    let (mut lock_after, mut writes) = capture(workspace, &lock, captures, &project.files)?;
    for (path, output, before) in pending {
        writes.push(Write {
            path: root.join(output),
            before,
            after: project
                .files
                .remove(&path)
                .ok_or("missing projected install output")?,
        });
    }

    if let Some(before) = &lock_before
        && serde_json::from_slice::<serde_json::Value>(before)?
            == serde_json::from_slice::<serde_json::Value>(&lock_after)?
    {
        lock_after.clone_from(before);
    }
    if lock_after.len() > MAX_JSON_BYTES {
        return Err(format!("registry lock exceeds {MAX_JSON_BYTES} bytes").into());
    }
    report.lock_changed = lock_before.as_ref() != Some(&lock_after);
    if report.lock_changed || !writes.is_empty() {
        // Check the lock baseline during repair as another install may have changed ownership.
        writes.push(Write {
            path: root.join(FRET_LOCK_FILE),
            before: lock_before,
            after: lock_after,
        });
        let recheck = || -> CliResult<()> {
            if capturing || !report.preserved.is_empty() {
                for (path, expected) in &project.files {
                    workspace.verify()?;
                    let output = output_path(path);
                    if read_file(root, &output, MAX_ASSET_BYTES)?.as_deref() != Some(expected) {
                        return Err(format!(
                            "{output}: unwritten install input changed during publication"
                        )
                        .into());
                    }
                }
                for path in &omitted {
                    let output = output_path(path);
                    if read_file(root, &output, MAX_ASSET_BYTES)?.is_some() {
                        return Err(format!(
                            "{output}: omitted install input appeared during publication"
                        )
                        .into());
                    }
                }
            }
            Ok(())
        };
        publish_checked(workspace, writes, recheck, recheck)?;
    }
    workspace.verify()?;
    Ok(report)
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct RegistryLock {
    schema_version: u32,
    packages: BTreeMap<String, String>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    install_projections: BTreeMap<String, String>,
    #[serde(default)]
    installs: Vec<LockedInstall>,
}

impl Default for RegistryLock {
    fn default() -> Self {
        Self {
            schema_version: FRET_LOCK_SCHEMA_VERSION,
            packages: BTreeMap::new(),
            install_projections: BTreeMap::new(),
            installs: Vec::new(),
        }
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct LockedInstall {
    recipe: String,
    mode: AddMode,
    dest: String,
    entry: String,
    source: Origin,
    recipes: Vec<Recipe>,
    files: BTreeMap<String, String>,
}

impl LockedInstall {
    fn same_install(&self, other: &Self) -> bool {
        self.recipe == other.recipe
            && self.mode == other.mode
            && (self.mode == AddMode::Import || self.dest == other.dest)
    }
}

#[derive(Default)]
struct LockIndex {
    packages: BTreeMap<String, String>,
    nominal_packages: BTreeMap<String, String>,
    directories: Vec<String>,
    files: BTreeMap<String, String>,
}

pub(super) fn read_lock(root: &PinnedDirectory) -> CliResult<Option<Vec<u8>>> {
    root.verify()?;
    let before = read_file(root.path(), FRET_LOCK_FILE, MAX_JSON_BYTES)?;
    root.verify()?;
    Ok(before)
}

impl RegistryLock {
    fn read(root: &PinnedDirectory) -> CliResult<(Self, Option<Vec<u8>>)> {
        let before = read_lock(root)?;
        let lock = match &before {
            Some(bytes) => Self::decode(bytes)?,
            None => Self::default(),
        };
        Ok((lock, before))
    }

    fn decode(bytes: &[u8]) -> CliResult<Self> {
        let mut lock: Self = serde_json::from_slice(bytes)
            .map_err(|error| format!("invalid registry lock {FRET_LOCK_FILE}: {error}"))?;
        lock.packages = read_package_mappings(bytes)?;
        lock.install_projections = read_projection_hashes(bytes)?;
        Ok(lock)
    }

    fn validated_index(&self) -> CliResult<LockIndex> {
        let index = self.index()?;
        if index
            .packages
            .iter()
            .any(|(package, directory)| self.packages.get(package) != Some(directory))
        {
            return Err(format!(
                "registry lock {FRET_LOCK_FILE} disagrees with its resolved import directories"
            )
            .into());
        }
        let other_directories = self
            .packages
            .iter()
            .filter(|(package, active)| index.nominal_packages.get(*package) != Some(*active))
            .map(|(_, active)| active.as_str());
        check_output_paths(
            index
                .directories
                .iter()
                .map(String::as_str)
                .chain(other_directories)
                .chain([FRET_LOCK_FILE, UPGRADE_STORE]),
        )?;
        Ok(index)
    }

    fn index(&self) -> CliResult<LockIndex> {
        if self.schema_version != FRET_LOCK_SCHEMA_VERSION {
            return Err(format!(
                "unsupported registry lock schema_version {}",
                self.schema_version
            )
            .into());
        }
        let mut index = LockIndex::default();
        let mut locations = BTreeMap::new();
        for install in &self.installs {
            if !install.dest.is_empty() {
                portable_path(&install.dest)?;
            }
            let selected = install
                .recipes
                .iter()
                .find(|recipe| recipe.id == install.recipe)
                .ok_or_else(|| {
                    format!(
                        "registry lock is missing selected recipe {}",
                        install.recipe
                    )
                })?;
            let entry = match install.mode {
                AddMode::Copy => join(
                    &join(&install.dest, package_path(&selected.id)?),
                    &selected.entry,
                ),
                AddMode::Import => format!("{}/{}", selected.id, selected.entry),
            };
            if install.entry != entry {
                return Err(format!("invalid registry lock entry for {}", install.recipe).into());
            }
            let mut file_count = 0;
            for recipe in &install.recipes {
                recipe.validate()?;
                let directory = join(&install.dest, package_path(&recipe.id)?);
                projections::check_install_directory(&directory)?;
                let mut active = &directory;
                if install.mode == AddMode::Import
                    && let Some(address) = self.install_projections.get(&recipe.id)
                    && let Some(mapped) = self.packages.get(&recipe.id)
                {
                    if mapped != &directory && *mapped != generation_directory(&directory, address)
                    {
                        return Err(format!(
                            "registry lock mapping for {} is outside its install directory ownership",
                            recipe.id
                        )
                        .into());
                    }
                    active = mapped;
                }
                if let Some((existing, previous)) = locations.insert(
                    directory.to_lowercase(),
                    (directory.clone(), (install.mode, recipe)),
                ) && (existing != directory
                    || previous.0 != install.mode
                    || previous.1.id != recipe.id
                    || (active == &directory && !same_package(previous.1, recipe)))
                {
                    return Err(format!("incompatible registry recipes share {directory}").into());
                }
                if install.mode == AddMode::Import
                    && let Some(previous) = index
                        .nominal_packages
                        .insert(recipe.id.clone(), directory.clone())
                    && previous != directory
                {
                    return Err(format!(
                        "{} already maps to {previous}; choose a common --dest",
                        recipe.id
                    )
                    .into());
                }
                if install.mode == AddMode::Import {
                    index.packages.insert(recipe.id.clone(), active.clone());
                }
                for asset in &recipe.files {
                    let path = join(&directory, &asset.path);
                    let digest = install
                        .files
                        .get(&path)
                        .filter(|hash| valid_digest(hash))
                        .ok_or_else(|| format!("missing installed checksum in lock for {path}"))?;
                    if active == &directory
                        && let Some(previous) = index.files.insert(path.clone(), digest.clone())
                        && previous != *digest
                    {
                        return Err(format!("incompatible registry file versions at {path}").into());
                    }
                    file_count += 1;
                }
            }
            if file_count != install.files.len() {
                return Err("registry lock has unexpected or duplicate installed files".into());
            }
        }
        index.directories = locations
            .into_values()
            .map(|(directory, _)| directory)
            .collect();
        check_output_paths(
            index
                .files
                .keys()
                .map(String::as_str)
                .chain([FRET_LOCK_FILE]),
        )?;
        Ok(index)
    }
}

fn same_package(left: &Recipe, right: &Recipe) -> bool {
    left.id == right.id
        && left.version == right.version
        && left.license == right.license
        && left.entry == right.entry
        && left.dependencies == right.dependencies
        && left.required_kits == right.required_kits
        && left
            .files
            .iter()
            .map(|asset| (&asset.path, &asset.sha256))
            .eq(right.files.iter().map(|asset| (&asset.path, &asset.sha256)))
}

fn check_output_paths<'a>(paths: impl Iterator<Item = &'a str>) -> CliResult<()> {
    let mut seen = BTreeMap::new();
    for path in paths {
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
                return Err(format!(
                    "registry output paths collide at {prefix:?} and {previous:?}"
                )
                .into());
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use std::{cell::RefCell, fs, path::Path};

    use serde_json::{Value, json};

    use super::{
        AddOptions, FRET_LOCK_FILE, install_with, package_roots,
        source::{GitSnapshot, MANIFEST, Transport},
    };
    use crate::{CliResult, files::PinnedDirectory};

    const HTTPS: &str = "https://fixtures.example/catalog/";
    const GIT: &str = "https://fixtures.example/registry.git";
    const COMMIT: &str = "6d0d86d9f4f435ad91c439ce9eda785cd6babbb8a";
    const ENTRY: &str = "@fret(1)\n\nexport component Main() {\n    row(w: 19dp)\n}\n";
    const FILE: &str = "sources/hello world.fret";
    const ENCODED_FILE: &str = "sources/hello%20world.fret";

    fn manifest() -> Vec<u8> {
        serde_json::to_vec(&json!({"schema_version": 1, "recipes": [{
            "id": "@sample/hello", "version": "2026.1.0", "license": "MIT", "entry": "src/hello.fret",
            "files": [{"path": "src/hello.fret", "uri": FILE, "sha256": fret_tooling::sha256(ENTRY.as_bytes())}]
        }]})).unwrap()
    }

    #[derive(Default)]
    struct FixtureTransport {
        requests: RefCell<Vec<String>>,
        corrupt: bool,
    }

    impl Transport for FixtureTransport {
        fn https(&self, url: &str, _limit: usize) -> CliResult<Vec<u8>> {
            self.requests.borrow_mut().push(url.into());
            match url.strip_prefix(HTTPS) {
                Some(MANIFEST) => Ok(manifest()),
                Some(ENCODED_FILE) => Ok(asset_bytes(self.corrupt)),
                _ => Err(format!("unexpected HTTPS fixture request {url:?}").into()),
            }
        }

        fn git(&self, url: &str, revision: &str) -> CliResult<Box<dyn GitSnapshot>> {
            self.requests.borrow_mut().push(format!("{url}#{revision}"));
            assert_eq!(url, GIT);
            assert_eq!(revision, "refs/tags/v2026.1");
            Ok(Box::new(FixtureSnapshot {
                corrupt: self.corrupt,
            }))
        }
    }

    struct FixtureSnapshot {
        corrupt: bool,
    }

    impl GitSnapshot for FixtureSnapshot {
        fn commit(&self) -> &str {
            COMMIT
        }

        fn read(&self, path: &str, _limit: usize) -> CliResult<Vec<u8>> {
            match path {
                MANIFEST => Ok(manifest()),
                FILE => Ok(asset_bytes(self.corrupt)),
                _ => Err(format!("unexpected Git fixture path {path:?}").into()),
            }
        }
    }

    fn asset_bytes(corrupt: bool) -> Vec<u8> {
        if corrupt {
            b"corrupt".to_vec()
        } else {
            ENTRY.as_bytes().to_vec()
        }
    }

    fn options(from: &str) -> AddOptions {
        serde_json::from_value(json!({
            "recipe": "hello", "from": from, "mode": "import", "dest": "vendor",
        }))
        .unwrap()
    }

    fn install(root: &Path, from: &str, transport: &FixtureTransport) -> Value {
        let report = install_with(root, &options(from), transport).unwrap();
        assert_eq!(report.entry, "@sample/hello/src/hello.fret");
        assert_eq!(
            fs::read_to_string(root.join("vendor/sample/hello/src/hello.fret")).unwrap(),
            ENTRY
        );
        assert_eq!(
            package_roots(&PinnedDirectory::new(root).unwrap()).unwrap()["@sample/hello"].path(),
            root.canonicalize().unwrap().join("vendor/sample/hello")
        );
        let bytes = fs::read(root.join(FRET_LOCK_FILE)).unwrap();
        serde_json::from_slice::<Value>(&bytes).unwrap()["installs"][0]["source"].clone()
    }

    #[test]
    fn https_registry_contract_resolves_relative_uris_and_records_the_manifest() {
        let workspace = tempfile::tempdir().unwrap();
        let transport = FixtureTransport::default();
        let source = install(workspace.path(), HTTPS, &transport);
        let uri = format!("{HTTPS}{MANIFEST}");
        assert_eq!(
            *transport.requests.borrow(),
            [uri.clone(), format!("{HTTPS}{ENCODED_FILE}")]
        );
        assert_eq!(
            source,
            json!({"kind": "https", "uri": uri, "manifest_sha256": fret_tooling::sha256(&manifest())})
        );
    }

    #[test]
    fn git_registry_contract_resolves_a_ref_and_records_the_snapshot() {
        let workspace = tempfile::tempdir().unwrap();
        let transport = FixtureTransport::default();
        let source = install(
            workspace.path(),
            &format!("git+{GIT}#refs/tags/v2026.1"),
            &transport,
        );
        assert_eq!(
            *transport.requests.borrow(),
            [format!("{GIT}#refs/tags/v2026.1")]
        );
        assert_eq!(
            source,
            json!({"kind": "git", "uri": GIT, "commit": COMMIT, "manifest_sha256": fret_tooling::sha256(&manifest())})
        );
    }

    #[test]
    fn both_remote_transports_reject_assets_with_the_wrong_checksum() {
        let workspace = tempfile::tempdir().unwrap();
        let transport = FixtureTransport {
            corrupt: true,
            ..Default::default()
        };
        for from in [HTTPS, &format!("git+{GIT}#refs/tags/v2026.1")] {
            let error = install_with(workspace.path(), &options(from), &transport).unwrap_err();
            assert!(error.to_string().contains("checksum or size mismatch"));
            assert!(fs::read_dir(workspace.path()).unwrap().next().is_none());
        }
    }

    #[cfg(unix)]
    #[test]
    fn installed_package_roots_reject_rebinding_and_workspace_aliases() {
        use fret_data::asset::AssetStatus;

        let temp = tempfile::tempdir().unwrap();
        let workspace = temp.path().join("project");
        fs::create_dir(&workspace).unwrap();
        install(&workspace, HTTPS, &FixtureTransport::default());
        let pinned = PinnedDirectory::new(&workspace).unwrap();
        let sources = crate::files::Sources {
            pinned_root: Some(pinned.clone()),
            ..Default::default()
        };
        let (files, _) = sources
            .resolve(Path::new("@sample/hello/src/hello.fret"))
            .unwrap();
        let mut provider = files.into_provider().unwrap();
        let package = workspace.join("vendor/sample/hello");
        let old_package = temp.path().join("original-package");
        fs::rename(&package, &old_package).unwrap();
        fs::create_dir(&package).unwrap();
        fs::write(package.join("hello.fret"), ENTRY).unwrap();
        assert!(matches!(
            provider.fetch("@sample/hello/src/hello.fret"),
            AssetStatus::Error(_)
        ));

        fs::remove_file(package.join("hello.fret")).unwrap();
        fs::remove_dir(&package).unwrap();
        std::os::unix::fs::symlink(&old_package, package).unwrap();
        assert!(package_roots(&pinned).is_err());
    }
}
