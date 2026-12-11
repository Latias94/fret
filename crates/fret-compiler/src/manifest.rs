//! Hostless `fret.toml` / `fret.lock` manifest discovery (`E601`), path containment (`E604`),
//! three-role validation (`E507`), Cargo-style `[lints]` / `[workspace.lints]` resolution, and
//! manifest health linting (`docs/fret-pkg-abi-spec.md` §1).

use std::collections::{BTreeMap, BTreeSet};

use fret_loader::BundleRole;
use serde::Deserialize;

use crate::diagnostics::{
    CompilerDiagnostic, LintGroup, LintLevel, LintSetting, ResolvedLintConfig, find_lint_rule,
    is_hard_error_code,
};

/// Exact required manifest filename (`E601_MANIFEST_CASE_MISMATCH` on case variants).
pub const MANIFEST_FILENAME: &str = "fret.toml";
/// Exact required lockfile filename (`E601_MANIFEST_CASE_MISMATCH` on case variants).
pub const LOCKFILE_FILENAME: &str = "fret.lock";

/// Hostless virtual filesystem seam for manifest discovery, source loading, and asset probing.
///
/// Paths use forward-slash relative or root-anchored strings (e.g. `""`, `"src/app.fret"`, `"pkg_a"`).
pub trait PackageFs {
    /// Lists exact on-disk entry names (basenames) directly inside `dir`, preserving exact case.
    fn list_dir(&self, dir: &str) -> Option<Vec<String>>;

    /// Reads raw bytes of a file at `path`.
    fn read_bytes(&self, path: &str) -> Option<Vec<u8>>;

    /// Reads a UTF-8 file at `path`.
    fn read_utf8(&self, path: &str) -> Option<String> {
        String::from_utf8(self.read_bytes(path)?).ok()
    }

    /// Returns `true` if `path` traverses a symlink escaping the package root.
    fn is_symlink_escape(&self, _path: &str) -> bool {
        false
    }
}

/// Deterministic in-memory `PackageFs` for hostless tests, LSP snapshots, and WASM builds.
#[derive(Debug, Default, Clone)]
pub struct MemoryPackageFs {
    files: BTreeMap<String, Vec<u8>>,
    symlink_escapes: BTreeSet<String>,
}

impl MemoryPackageFs {
    /// Creates an empty in-memory package filesystem.
    pub fn new() -> Self {
        Self::default()
    }

    /// Inserts or replaces a UTF-8 file at `path`.
    pub fn insert_text(&mut self, path: impl Into<String>, content: impl AsRef<str>) {
        self.insert_bytes(path, content.as_ref().as_bytes().to_vec());
    }

    /// Inserts or replaces raw bytes at `path`.
    pub fn insert_bytes(&mut self, path: impl Into<String>, bytes: Vec<u8>) {
        let norm = trim_slashes(&path.into());
        self.files.insert(norm, bytes);
    }

    /// Marks `path` as a symlink escaping `PACKAGE_ROOT` (triggers `E604`).
    pub fn mark_symlink_escape(&mut self, path: impl Into<String>) {
        self.symlink_escapes.insert(trim_slashes(&path.into()));
    }
}

impl PackageFs for MemoryPackageFs {
    fn list_dir(&self, dir: &str) -> Option<Vec<String>> {
        let prefix = trim_slashes(dir);
        let mut entries = BTreeSet::new();
        let mut dir_exists = prefix.is_empty();
        for key in self.files.keys() {
            if prefix.is_empty() {
                if let Some(first) = key.split('/').next()
                    && !first.is_empty()
                {
                    entries.insert(first.to_owned());
                }
            } else if let Some(rest) = key.strip_prefix(&format!("{prefix}/")) {
                dir_exists = true;
                if let Some(first) = rest.split('/').next()
                    && !first.is_empty()
                {
                    entries.insert(first.to_owned());
                }
            }
        }
        dir_exists.then(|| entries.into_iter().collect())
    }

    fn read_bytes(&self, path: &str) -> Option<Vec<u8>> {
        self.files.get(&trim_slashes(path)).cloned()
    }

    fn is_symlink_escape(&self, path: &str) -> bool {
        self.symlink_escapes.contains(&trim_slashes(path))
    }
}

fn trim_slashes(path: &str) -> String {
    path.trim_matches('/').to_owned()
}

fn parent_dir(dir: &str) -> Option<&str> {
    let trimmed = dir.trim_matches('/');
    if trimmed.is_empty() {
        return None;
    }
    match trimmed.rsplit_once('/') {
        Some((parent, _)) => Some(parent),
        None => Some(""),
    }
}

fn join_path(base: &str, name: &str) -> String {
    let base = base.trim_matches('/');
    let name = name.trim_matches('/');
    if base.is_empty() {
        name.to_owned()
    } else if name.is_empty() {
        base.to_owned()
    } else {
        format!("{base}/{name}")
    }
}

/// Normalizes a relative path inside `root` (`E604_PATH_TRAVERSAL_FORBIDDEN` if it escapes `root` or crosses a symlink).
pub fn normalize_contained_path(
    fs: &dyn PackageFs,
    root: &str,
    rel_dir: &str,
    candidate: &str,
) -> Result<String, CompilerDiagnostic> {
    if candidate.is_empty() || candidate.starts_with('/') || candidate.contains('\\') {
        return Err(CompilerDiagnostic::error(
            "E604",
            candidate,
            None,
            "path must be relative and use forward slashes inside package root",
        ));
    }
    let mut stack: Vec<&str> = Vec::new();
    for seg in rel_dir.split('/').filter(|s| !s.is_empty() && *s != ".") {
        stack.push(seg);
    }
    for seg in candidate.split('/') {
        match seg {
            "" | "." => {}
            ".." => {
                if stack.pop().is_none() {
                    return Err(CompilerDiagnostic::error(
                        "E604",
                        candidate,
                        None,
                        "relative path escapes package root boundary",
                    ));
                }
            }
            part => stack.push(part),
        }
    }
    let rel_norm = stack.join("/");
    let full = join_path(root, &rel_norm);
    if fs.is_symlink_escape(&full) {
        return Err(CompilerDiagnostic::error(
            "E604",
            candidate,
            None,
            "path crosses a symlink escaping package root boundary",
        ));
    }
    Ok(rel_norm)
}

/// Upward discovery of exact lowercase `fret.toml` (and case check for `fret.lock`).
pub fn discover_package_root(
    fs: &dyn PackageFs,
    start_dir: &str,
) -> Result<String, CompilerDiagnostic> {
    let mut current = Some(trim_slashes(start_dir));
    while let Some(dir) = current {
        if let Some(entries) = fs.list_dir(&dir) {
            let mut exact_manifest = false;
            for entry in &entries {
                if entry == MANIFEST_FILENAME {
                    exact_manifest = true;
                } else if entry.eq_ignore_ascii_case(MANIFEST_FILENAME) {
                    return Err(CompilerDiagnostic::error(
                        "E601",
                        join_path(&dir, entry),
                        None,
                        format!(
                            "manifest filename must be exact lowercase `{MANIFEST_FILENAME}`, found `{entry}`"
                        ),
                    ));
                } else if entry != LOCKFILE_FILENAME
                    && entry.eq_ignore_ascii_case(LOCKFILE_FILENAME)
                {
                    return Err(CompilerDiagnostic::error(
                        "E601",
                        join_path(&dir, entry),
                        None,
                        format!(
                            "lockfile filename must be exact lowercase `{LOCKFILE_FILENAME}`, found `{entry}`"
                        ),
                    ));
                }
            }
            if exact_manifest {
                return Ok(dir);
            }
        }
        current = parent_dir(&dir).map(str::to_owned);
    }
    Err(CompilerDiagnostic::error(
        "E601",
        start_dir,
        None,
        "could not locate exact lowercase `fret.toml` in current or ancestor directories",
    ))
}

/// Three package roles defined in `docs/fret-pkg-abi-spec.md` §1.2.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PackageRole {
    /// Reusable component/token library (no runtime bundle emission).
    Library,
    /// Host-bound application emitting `app.fretb`.
    App,
    /// Third-party skin/theme override bundle emitting `mod.fretb` / `.fretpak`.
    Mod,
}

impl PackageRole {
    /// Converts `App`/`Mod` to the binary container `BundleRole` (`Library` returns `None`).
    pub const fn bundle_role(self) -> Option<BundleRole> {
        match self {
            Self::Library => None,
            Self::App => Some(BundleRole::App),
            Self::Mod => Some(BundleRole::Mod),
        }
    }
}

/// Binary SemVer tuple `[major, minor, patch]` encoded in `0x01 StaticAdmission`.
pub type SemVer = [u16; 3];

/// Half-open SemVer range `[min, max_excl)` parsed from `[mod] target_version`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SemVerRange {
    /// Inclusive lower bound.
    pub min: SemVer,
    /// Exclusive upper bound (`min < max_excl`).
    pub max_excl: SemVer,
}

/// Parses `"major.minor.patch"` or `"major.minor"` into `[u16; 3]`.
pub fn parse_semver(raw: &str) -> Option<SemVer> {
    let trimmed = raw.trim();
    let mut parts = trimmed.split('.');
    let major = parts.next()?.parse::<u16>().ok()?;
    let minor = parts.next()?.parse::<u16>().ok()?;
    let patch = match parts.next() {
        Some(s) => s.parse::<u16>().ok()?,
        None => 0,
    };
    if parts.next().is_some() {
        return None;
    }
    Some([major, minor, patch])
}

/// Parses `[mod] target_version` syntax such as `">=1.0, <2.0"` into a binary half-open range.
pub fn parse_target_version_range(raw: &str) -> Option<SemVerRange> {
    let mut min: Option<SemVer> = None;
    let mut max_excl: Option<SemVer> = None;
    for clause in raw.split(',') {
        let c = clause.trim();
        if let Some(rest) = c.strip_prefix(">=") {
            min = Some(parse_semver(rest)?);
        } else {
            let rest = c.strip_prefix('<')?;
            if rest.starts_with('=') {
                return None;
            }
            max_excl = Some(parse_semver(rest)?);
        }
    }
    let min = min?;
    let max_excl = max_excl?;
    (min < max_excl).then_some(SemVerRange { min, max_excl })
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawManifest {
    package: Option<RawPackage>,
    workspace: Option<RawWorkspace>,
    #[serde(rename = "mod")]
    mod_section: Option<RawModSection>,
    #[serde(default)]
    dependencies: BTreeMap<String, RawDependency>,
    #[serde(default)]
    exports: BTreeMap<String, String>,
    #[serde(default)]
    fonts: RawFonts,
    #[serde(default)]
    assets: RawAssets,
    i18n: Option<RawI18n>,
    controls: Option<RawControls>,
    lints: Option<RawLints>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPackage {
    name: String,
    version: String,
    role: PackageRole,
    fret: Option<String>,
    entry: Option<String>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawWorkspace {
    #[serde(default)]
    members: Vec<String>,
    #[serde(default)]
    dependencies: BTreeMap<String, RawDependency>,
    #[serde(default)]
    lints: BTreeMap<String, RawLintEntry>,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawModSection {
    target: String,
    target_version: String,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDependencyTable {
    version: Option<String>,
    path: Option<String>,
    workspace: Option<bool>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum RawDependency {
    Version(String),
    Table(RawDependencyTable),
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFonts {
    #[serde(default)]
    families: BTreeMap<String, RawFontFamily>,
    #[serde(default)]
    lang_overrides: BTreeMap<String, Vec<String>>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawFontFamily {
    #[serde(default)]
    files: Vec<String>,
    #[serde(default)]
    fallback: Vec<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawAssets {
    #[serde(default)]
    include: Vec<String>,
    #[serde(default)]
    cursors: BTreeMap<String, RawCursorAsset>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawCursorAsset {
    file: String,
    hotspot: [u32; 2],
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawI18n {
    canonical: String,
    #[serde(default)]
    locales: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawControls {
    catalog: String,
}

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawWorkspaceLints {
    workspace: bool,
}

#[derive(Debug, Deserialize)]
#[serde(untagged)]
enum RawLints {
    Workspace(RawWorkspaceLints),
    Entries(BTreeMap<String, RawLintEntry>),
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct RawDetailedLint {
    level: LintLevel,
    #[serde(default)]
    priority: i32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(untagged)]
enum RawLintEntry {
    Level(LintLevel),
    Detailed(RawDetailedLint),
}

impl RawLintEntry {
    fn to_setting(&self) -> LintSetting {
        match self {
            Self::Level(level) => LintSetting {
                level: *level,
                priority: 0,
            },
            Self::Detailed(d) => LintSetting {
                level: d.level,
                priority: d.priority,
            },
        }
    }
}

/// Validated dependency entry from `[dependencies]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DependencySpec {
    /// Optional SemVer requirement string.
    pub version: Option<String>,
    /// Optional workspace/package-relative path.
    pub path: Option<String>,
    /// Whether inherited from `[workspace.dependencies]`.
    pub workspace: bool,
}

/// Validated `[fonts.families]` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FontFamilySpec {
    /// Contained font file paths inside package root.
    pub files: Vec<String>,
    /// Ordered fallback logical family names.
    pub fallback: Vec<String>,
}

/// Validated `[assets.cursors.<name>]` entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CursorAssetSpec {
    /// Contained cursor image path inside package root.
    pub file: String,
    /// `[x, y]` cursor hotspot in logical pixels.
    pub hotspot: [u32; 2],
}

/// Validated `[i18n]` contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct I18nSpec {
    /// Contained canonical `.ftl` file path.
    pub canonical: String,
    /// Declared BCP-47 locale tags.
    pub locales: Vec<String>,
}

/// Validated `[controls]` custom-control catalog contract.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ControlsSpec {
    /// Contained custom-control catalog path inside package root.
    pub catalog: String,
}

/// Validated `[mod]` section (required iff `role == PackageRole::Mod`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ModTargetSpec {
    /// Target host application package ID (hashed into `TargetPkgIdHash`).
    pub target: String,
    /// Parsed binary SemVer half-open range `[min, max_excl)`.
    pub target_version: SemVerRange,
}

/// Validated `[workspace]` section (optional).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct WorkspaceManifest {
    /// Member package directory paths.
    pub members: Vec<String>,
    /// Workspace-shared dependencies.
    pub dependencies: BTreeMap<String, DependencySpec>,
    /// Workspace-shared `[workspace.lints]` configuration.
    pub lints: ResolvedLintConfig,
}

/// Validated `@fret(1)` `fret.toml` package manifest.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PackageManifest {
    /// Package name.
    pub name: String,
    /// Parsed SemVer `[major, minor, patch]`.
    pub version: SemVer,
    /// Package role (`library`, `app`, `mod`).
    pub role: PackageRole,
    /// Optional `fret` compiler version requirement.
    pub fret_req: Option<String>,
    /// Contained entry `.fret` path (required for `app` and `mod`).
    pub entry: Option<String>,
    /// Mod target specification (present iff `role == PackageRole::Mod`).
    pub mod_target: Option<ModTargetSpec>,
    /// Declared dependencies.
    pub dependencies: BTreeMap<String, DependencySpec>,
    /// Explicit public subpath facade (`"."`, `"./types"`, ... -> contained module path).
    pub exports: BTreeMap<String, String>,
    /// Registered logical font families (`E605`).
    pub font_families: BTreeMap<String, FontFamilySpec>,
    /// BCP-47 language font overrides.
    pub font_lang_overrides: BTreeMap<String, Vec<String>>,
    /// Asset include globs.
    pub asset_includes: Vec<String>,
    /// Custom cursor definitions.
    pub cursors: BTreeMap<String, CursorAssetSpec>,
    /// Optional `[i18n]` specification.
    pub i18n: Option<I18nSpec>,
    /// Optional `[controls]` custom-control catalog specification.
    pub controls: Option<ControlsSpec>,
    /// Resolved lint configuration (incorporating `[workspace.lints]` when `workspace = true`).
    pub lints: ResolvedLintConfig,
}

fn convert_dep(dep: RawDependency) -> DependencySpec {
    match dep {
        RawDependency::Version(v) => DependencySpec {
            version: Some(v),
            path: None,
            workspace: false,
        },
        RawDependency::Table(t) => DependencySpec {
            version: t.version,
            path: t.path,
            workspace: t.workspace.unwrap_or(false),
        },
    }
}

fn parse_lint_entries(
    entries: &BTreeMap<String, RawLintEntry>,
    manifest_path: &str,
    diagnostics: &mut Vec<CompilerDiagnostic>,
) -> ResolvedLintConfig {
    let mut cfg = ResolvedLintConfig::default();
    for (key, raw) in entries {
        if is_hard_error_code(key) {
            diagnostics.push(CompilerDiagnostic::error(
                "E608",
                manifest_path,
                None,
                format!("hard error code `{key}` cannot be configured or disabled in [lints]"),
            ));
            continue;
        }
        let setting = raw.to_setting();
        if let Some(group) = LintGroup::from_name(key) {
            cfg.set_group(group, setting);
        } else if find_lint_rule(key).is_some() {
            cfg.set_rule(key.clone(), setting);
        } else {
            diagnostics.push(CompilerDiagnostic::error(
                "E608",
                manifest_path,
                None,
                format!("unknown lint or lint group `{key}` in [lints]"),
            ));
        }
    }
    cfg
}

/// Parses and validates a `fret.toml` string inside `package_root`, optionally inheriting `workspace_lints`.
pub fn parse_manifest(
    fs: &dyn PackageFs,
    package_root: &str,
    toml_source: &str,
    workspace: Option<&WorkspaceManifest>,
) -> (
    Option<PackageManifest>,
    Option<WorkspaceManifest>,
    Vec<CompilerDiagnostic>,
) {
    let manifest_path = join_path(package_root, MANIFEST_FILENAME);
    let mut diagnostics = Vec::new();
    let raw: RawManifest = match toml::from_str(toml_source) {
        Ok(m) => m,
        Err(err) => {
            diagnostics.push(CompilerDiagnostic::error(
                "E608",
                &manifest_path,
                None,
                format!("invalid fret.toml syntax: {err}"),
            ));
            return (None, None, diagnostics);
        }
    };

    let parsed_ws = raw.workspace.map(|ws| {
        let lints = parse_lint_entries(&ws.lints, &manifest_path, &mut diagnostics);
        WorkspaceManifest {
            members: ws.members,
            dependencies: ws
                .dependencies
                .into_iter()
                .map(|(k, v)| (k, convert_dep(v)))
                .collect(),
            lints,
        }
    });

    let Some(pkg) = raw.package else {
        return (None, parsed_ws, diagnostics);
    };

    let Some(version) = parse_semver(&pkg.version) else {
        diagnostics.push(CompilerDiagnostic::error(
            "E608",
            &manifest_path,
            None,
            format!("invalid [package] version `{}`", pkg.version),
        ));
        return (None, parsed_ws, diagnostics);
    };

    let entry = match pkg.entry {
        Some(e) => match normalize_contained_path(fs, package_root, "", &e) {
            Ok(norm) => Some(norm),
            Err(diag) => {
                diagnostics.push(diag);
                None
            }
        },
        None => {
            if matches!(pkg.role, PackageRole::App | PackageRole::Mod) {
                diagnostics.push(CompilerDiagnostic::error(
                    "E608",
                    &manifest_path,
                    None,
                    "role `app` and `mod` packages must specify `[package] entry`",
                ));
            }
            None
        }
    };

    let mod_target = match (pkg.role, raw.mod_section) {
        (PackageRole::Mod, Some(m)) => match parse_target_version_range(&m.target_version) {
            Some(range) => Some(ModTargetSpec {
                target: m.target,
                target_version: range,
            }),
            None => {
                diagnostics.push(CompilerDiagnostic::error(
                    "E609",
                    &manifest_path,
                    None,
                    format!(
                        "invalid [mod] target_version `{}`; expected half-open range like `>=1.0, <2.0`",
                        m.target_version
                    ),
                ));
                None
            }
        },
        (PackageRole::Mod, None) => {
            diagnostics.push(CompilerDiagnostic::error(
                "E507",
                &manifest_path,
                None,
                "role `mod` packages require a `[mod]` section with `target` and `target_version`",
            ));
            None
        }
        (PackageRole::App | PackageRole::Library, Some(_)) => {
            diagnostics.push(CompilerDiagnostic::error(
                "E507",
                &manifest_path,
                None,
                "only `role = \"mod\"` packages may declare a `[mod]` section",
            ));
            None
        }
        (PackageRole::App | PackageRole::Library, None) => None,
    };

    let mut exports = BTreeMap::new();
    for (subpath, target) in raw.exports {
        if subpath != "." && !subpath.starts_with("./") {
            diagnostics.push(CompilerDiagnostic::error(
                "E603",
                &manifest_path,
                None,
                format!("export subpath `{subpath}` must be `.` or start with `./`"),
            ));
            continue;
        }
        match normalize_contained_path(fs, package_root, "", &target) {
            Ok(norm) => {
                exports.insert(subpath, norm);
            }
            Err(diag) => diagnostics.push(diag),
        }
    }

    let mut font_families = BTreeMap::new();
    for (family, spec) in raw.fonts.families {
        let mut files = Vec::new();
        for f in spec.files {
            match normalize_contained_path(fs, package_root, "", &f) {
                Ok(norm) => files.push(norm),
                Err(diag) => diagnostics.push(diag),
            }
        }
        font_families.insert(
            family,
            FontFamilySpec {
                files,
                fallback: spec.fallback,
            },
        );
    }

    let mut cursors = BTreeMap::new();
    for (name, c) in raw.assets.cursors {
        match normalize_contained_path(fs, package_root, "", &c.file) {
            Ok(norm) => {
                cursors.insert(
                    name,
                    CursorAssetSpec {
                        file: norm,
                        hotspot: c.hotspot,
                    },
                );
            }
            Err(diag) => diagnostics.push(diag),
        }
    }

    let i18n =
        raw.i18n.and_then(
            |i| match normalize_contained_path(fs, package_root, "", &i.canonical) {
                Ok(canonical) => Some(I18nSpec {
                    canonical,
                    locales: i.locales,
                }),
                Err(diag) => {
                    diagnostics.push(diag);
                    None
                }
            },
        );

    let controls = raw.controls.and_then(|c| {
        if c.catalog
            .contains(['\\', ':', '*', '?', '[', ']', '{', '}'])
            || c.catalog
                .split('/')
                .any(|part| matches!(part, "" | "." | ".."))
        {
            diagnostics.push(CompilerDiagnostic::error(
                "E604",
                &manifest_path,
                None,
                format!(
                    "catalog `{}` must be a literal relative path inside package root",
                    c.catalog
                ),
            ));
            return None;
        }
        match normalize_contained_path(fs, package_root, "", &c.catalog) {
            Ok(catalog) => Some(ControlsSpec { catalog }),
            Err(diag) => {
                diagnostics.push(diag);
                None
            }
        }
    });

    let active_ws = workspace.or(parsed_ws.as_ref());
    let lints = match raw.lints {
        None => ResolvedLintConfig::default(),
        Some(RawLints::Workspace(RawWorkspaceLints { workspace: true })) => {
            if let Some(ws) = active_ws {
                ws.lints.clone()
            } else {
                diagnostics.push(CompilerDiagnostic::error(
                    "E608",
                    &manifest_path,
                    None,
                    "`[lints] workspace = true` requires an enclosing `[workspace.lints]`",
                ));
                ResolvedLintConfig::default()
            }
        }
        Some(RawLints::Workspace(RawWorkspaceLints { workspace: false })) => {
            ResolvedLintConfig::default()
        }
        Some(RawLints::Entries(entries)) => {
            parse_lint_entries(&entries, &manifest_path, &mut diagnostics)
        }
    };

    let dependencies = raw
        .dependencies
        .into_iter()
        .map(|(k, v)| (k, convert_dep(v)))
        .collect();

    let manifest = PackageManifest {
        name: pkg.name,
        version,
        role: pkg.role,
        fret_req: pkg.fret,
        entry,
        mod_target,
        dependencies,
        exports,
        font_families,
        font_lang_overrides: raw.fonts.lang_overrides,
        asset_includes: raw.assets.include,
        cursors,
        i18n,
        controls,
        lints,
    };

    (Some(manifest), parsed_ws, diagnostics)
}

/// Usage summary collected by the semantic linker to drive Cargo-grade manifest health lints.
#[derive(Debug, Default, Clone)]
pub struct ManifestUsageReport {
    /// Package dependency names actually imported in source modules.
    pub used_dependencies: BTreeSet<String>,
    /// Logical font family names referenced in tokens/themes/components.
    pub used_font_families: BTreeSet<String>,
    /// Asset globs or paths matched by at least one referenced asset.
    pub used_asset_globs: BTreeSet<String>,
    /// Localization message keys referenced by `t(...)`.
    pub used_i18n_keys: BTreeSet<String>,
    /// All message keys defined in the canonical `.ftl` file.
    pub declared_i18n_keys: BTreeSet<String>,
}

/// Runs Cargo-grade manifest hygiene lints against a validated `PackageManifest`.
pub fn lint_manifest(
    manifest: &PackageManifest,
    usage: &ManifestUsageReport,
    manifest_path: &str,
) -> Vec<CompilerDiagnostic> {
    let mut out = Vec::new();
    let cfg = &manifest.lints;

    for dep in manifest.dependencies.keys() {
        if !usage.used_dependencies.contains(dep)
            && let Some(d) = CompilerDiagnostic::from_lint(
                cfg,
                "unused_dependency",
                manifest_path,
                None,
                format!("dependency `{dep}` declared in [dependencies] is never imported"),
            )
        {
            out.push(d);
        }
    }

    for (family, spec) in &manifest.font_families {
        if !usage.used_font_families.contains(family)
            && let Some(d) = CompilerDiagnostic::from_lint(
                cfg,
                "unused_font_family",
                manifest_path,
                None,
                format!("font family `{family}` declared in [fonts.families] is never referenced"),
            )
        {
            out.push(d);
        }
        if spec.fallback.is_empty()
            && let Some(d) = CompilerDiagnostic::from_lint(
                cfg,
                "missing_font_fallback",
                manifest_path,
                None,
                format!("font family `{family}` omits a fallback chain"),
            )
        {
            out.push(d);
        }
    }

    for glob in &manifest.asset_includes {
        if !usage.used_asset_globs.contains(glob)
            && let Some(d) = CompilerDiagnostic::from_lint(
                cfg,
                "unused_asset_glob",
                manifest_path,
                None,
                format!("asset glob `{glob}` in [assets].include has no referenced assets"),
            )
        {
            out.push(d);
        }
    }

    for key in &usage.declared_i18n_keys {
        if !usage.used_i18n_keys.contains(key)
            && let Some(d) = CompilerDiagnostic::from_lint(
                cfg,
                "unused_i18n_key",
                manifest_path,
                None,
                format!("i18n message key `{key}` in canonical .ftl is never referenced"),
            )
        {
            out.push(d);
        }
    }

    if let Some(i18n) = &manifest.i18n {
        for locale in &i18n.locales {
            let needs_override = locale.starts_with("ja")
                || locale.starts_with("zh-Hant")
                || locale.starts_with("zh-TW")
                || locale.starts_with("zh-HK");
            if needs_override {
                let prefix = locale.split('-').next().unwrap_or(locale.as_str());
                let covered = manifest.font_lang_overrides.contains_key(locale)
                    || manifest.font_lang_overrides.contains_key(prefix);
                if !covered
                    && let Some(d) = CompilerDiagnostic::from_lint(
                        cfg,
                        "missing_locale_font_override",
                        manifest_path,
                        None,
                        format!(
                            "locale `{locale}` in [i18n].locales lacks a matching [fonts.lang_overrides] entry"
                        ),
                    )
                {
                    out.push(d);
                }
            }
        }
    }

    if let Some(m) = &manifest.mod_target {
        let min_major = m.target_version.min[0];
        let max_major = m.target_version.max_excl[0];
        let spans_multiple_majors = max_major > min_major.saturating_add(1)
            || (max_major == min_major.saturating_add(1)
                && (m.target_version.max_excl[1] > 0 || m.target_version.max_excl[2] > 0));
        if spans_multiple_majors
            && let Some(d) = CompilerDiagnostic::from_lint(
                cfg,
                "overbroad_mod_target_version",
                manifest_path,
                None,
                format!(
                    "[mod] target_version spans multiple major versions ({:?}..{:?})",
                    m.target_version.min, m.target_version.max_excl
                ),
            )
        {
            out.push(d);
        }
    }

    out
}

/// Checks `[workspace.dependencies]` for dependencies unused by any workspace member.
pub fn lint_workspace_unused_dependencies(
    workspace: &WorkspaceManifest,
    used_by_members: &BTreeSet<String>,
    manifest_path: &str,
) -> Vec<CompilerDiagnostic> {
    let mut out = Vec::new();
    for dep in workspace.dependencies.keys() {
        if !used_by_members.contains(dep)
            && let Some(d) = CompilerDiagnostic::from_lint(
                &workspace.lints,
                "unused_workspace_dependency",
                manifest_path,
                None,
                format!("workspace dependency `{dep}` is not used by any member package"),
            )
        {
            out.push(d);
        }
    }
    out
}
