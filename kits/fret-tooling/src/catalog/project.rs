use std::{
    collections::BTreeMap,
    ffi::OsString,
    io,
    path::{Path, PathBuf},
    sync::{Arc, OnceLock},
};

use super::{build_standard_catalog, load_descriptor_catalog_json};
use fret_compiler::PackageFs;
use fret_data::{
    patch::CustomTagSpec,
    schema::{DescriptorCatalog, TagDescriptor},
};

pub(crate) use fret_compiler::catalog::controller_key;

/// Recommended suffix for catalog files watched by editors.
pub const CONTROL_CATALOG_SUFFIX: &str = ".fret-controls.json";

#[derive(Clone, Debug, thiserror::Error)]
#[error("{path}: {code}: {message}")]
pub struct ProjectCatalogError {
    pub path: PathBuf,
    pub code: &'static str,
    pub message: String,
}

impl ProjectCatalogError {
    fn new(path: &Path, code: &'static str, message: impl ToString) -> Self {
        Self {
            path: path.to_owned(),
            code,
            message: message.to_string(),
        }
    }

    pub fn diagnostic(&self, uri: &str) -> crate::Diagnostic {
        let mut diagnostic = crate::Diagnostic::unresolved(uri, &self.message);
        diagnostic.code = self.code;
        diagnostic
    }
}

/// Finds the nearest package manifest, using exact directory entry names on every filesystem.
pub fn discover_project_manifest(
    directory: &Path,
    mut list: impl FnMut(&Path) -> io::Result<Vec<OsString>>,
) -> Result<Option<PathBuf>, ProjectCatalogError> {
    for ancestor in directory.ancestors() {
        let names = match list(ancestor) {
            Ok(names) => names,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(ProjectCatalogError::new(ancestor, "E601", error)),
        };
        for name in &names {
            let Some(name) = name.to_str() else { continue };
            for exact in [
                fret_compiler::MANIFEST_FILENAME,
                fret_compiler::LOCKFILE_FILENAME,
            ] {
                if name != exact && name.eq_ignore_ascii_case(exact) {
                    return Err(ProjectCatalogError::new(
                        &ancestor.join(name),
                        "E601",
                        format!("rename `{name}` to `{exact}`"),
                    ));
                }
            }
        }
        if names
            .iter()
            .any(|name| name == fret_compiler::MANIFEST_FILENAME)
        {
            return Ok(Some(ancestor.join(fret_compiler::MANIFEST_FILENAME)));
        }
    }
    Ok(None)
}

/// An immutable authoring catalog and the built-in runtime registrations.
#[derive(Clone, Debug)]
pub struct ProjectCatalog {
    controls: Arc<ProjectControls>,
    path: Option<PathBuf>,
    relative_catalog: Option<PathBuf>,
}

#[derive(Debug)]
struct ProjectControls {
    descriptors: DescriptorCatalog,
    source: Option<String>,
    digest: Option<String>,
}

impl Default for ProjectCatalog {
    fn default() -> Self {
        Self::standard().clone()
    }
}

impl ProjectCatalog {
    pub(crate) fn standard() -> &'static Self {
        static STANDARD: OnceLock<ProjectCatalog> = OnceLock::new();
        STANDARD.get_or_init(|| Self {
            controls: Arc::new(ProjectControls {
                descriptors: build_standard_catalog(standard_tags()),
                source: None,
                digest: None,
            }),
            path: None,
            relative_catalog: None,
        })
    }

    /// Reads the literal `[controls].catalog` path from `fret.toml`.
    /// An explicit catalog replaces that path. The host supplies reads and enforces
    /// containment for manifest-relative files.
    pub fn load(
        manifest: Option<&Path>,
        override_path: Option<&Path>,
        mut read: impl FnMut(&Path) -> io::Result<String>,
    ) -> Result<Self, ProjectCatalogError> {
        let path = if let Some(path) = override_path {
            Some(path.to_owned())
        } else if let Some(path) = manifest {
            manifest_catalog_path(
                path,
                &read(path).map_err(|error| ProjectCatalogError::new(path, "E608", error))?,
            )?
        } else {
            None
        };
        let Some(path) = path else {
            return Ok(Self::default());
        };
        let standard = Self::standard();
        let mut descriptors = standard.descriptors().clone();
        let mut names: BTreeMap<_, _> = descriptors
            .iter()
            .map(|descriptor| (controller_key(&descriptor.key), identity(descriptor)))
            .collect();
        let source = read(&path).map_err(|error| {
            let code = if override_path.is_none() && error.kind() == io::ErrorKind::PermissionDenied
            {
                "E604"
            } else {
                "E608"
            };
            ProjectCatalogError::new(&path, code, error)
        })?;
        let supplied = load_descriptor_catalog_json(&source)
            .map_err(|error| ProjectCatalogError::new(&path, "E608", error))?;
        for descriptor in supplied.iter() {
            let id = identity(descriptor);
            if let Some(existing) = names.insert(controller_key(&descriptor.key), id.clone()) {
                return Err(ProjectCatalogError::new(
                    &path,
                    "E608",
                    format!("control `{id}` conflicts with runtime registration `{existing}`"),
                ));
            }
            descriptors
                .register(descriptor.clone())
                .map_err(|error| ProjectCatalogError::new(&path, "E608", error))?;
        }
        let relative_catalog = if override_path.is_none() {
            manifest
                .and_then(Path::parent)
                .and_then(|root| path.strip_prefix(root).ok())
                .map(Path::to_owned)
        } else {
            None
        };
        Ok(Self {
            controls: Arc::new(ProjectControls {
                descriptors,
                digest: Some(crate::sha256(source.as_bytes())),
                source: Some(source),
            }),
            path: Some(path),
            relative_catalog,
        })
    }

    pub fn descriptors(&self) -> &DescriptorCatalog {
        &self.controls.descriptors
    }

    /// Runtime behavior registrations compiled into the tooling host. External
    /// descriptors are retained in `descriptors` and checked by the compiler.
    pub fn tags(&self) -> &[CustomTagSpec] {
        standard_tags()
    }

    /// Resolves a `wraps` controller name to its catalog descriptor key,
    /// excluding built-in primitive layout and paint elements (`fret-data`).
    pub fn controller_key_for(&self, name: &str) -> Option<&str> {
        let key = controller_key(name);
        self.controls.descriptors.iter().find_map(|descriptor| {
            (descriptor.package != "fret-data" && controller_key(&descriptor.key) == key)
                .then_some(descriptor.key.as_str())
        })
    }

    /// Resolves a direct element tag name to a non-primitive catalog descriptor key.
    /// Unlike [`Self::controller_key_for`], this requires an exact tag key match so
    /// built-in primitives like `button` do not collide with `base_button`.
    pub fn tag_controller_key(&self, tag: &str) -> Option<&str> {
        self.controls.descriptors.iter().find_map(|descriptor| {
            (descriptor.package != "fret-data" && descriptor.key == tag)
                .then_some(descriptor.key.as_str())
        })
    }

    /// Supplies the same catalog snapshot to package compilation and subsequent
    /// source-backed compilation of the captured inputs.
    pub fn package_files<'a>(&'a self, fs: &'a impl PackageFs, root: &Path) -> impl PackageFs + 'a {
        let manifest = root.join(fret_compiler::MANIFEST_FILENAME);
        let explicit_catalog = self
            .digest()
            .filter(|_| self.relative_catalog.is_none())
            .map(|digest| format!(".fret-{digest}{CONTROL_CATALOG_SUFFIX}"));
        let catalog = explicit_catalog
            .as_deref()
            .map(Path::new)
            .or(self.relative_catalog.as_deref())
            .map(|path| root.join(path));
        CatalogFiles {
            fs,
            manifest,
            catalog,
            explicit_catalog,
            source: self.controls.source.as_deref(),
        }
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn digest(&self) -> Option<&str> {
        self.controls.digest.as_deref()
    }
}

fn manifest_catalog_path(path: &Path, text: &str) -> Result<Option<PathBuf>, ProjectCatalogError> {
    let (package, _, diagnostics) =
        fret_compiler::parse_manifest(&fret_compiler::MemoryPackageFs::new(), "", text, None);
    if let Some(error) = diagnostics
        .iter()
        .find(|item| item.severity == fret_compiler::Severity::Error)
    {
        return Err(ProjectCatalogError::new(
            path,
            crate::compiler_diagnostics::compiler_code(&error.code),
            &error.message,
        ));
    }
    Ok(package
        .and_then(|package| package.controls)
        .map(|controls| path.with_file_name(controls.catalog)))
}

fn identity(descriptor: &TagDescriptor) -> String {
    format!("{}::{}", descriptor.package, descriptor.key)
}

fn standard_tags() -> &'static [CustomTagSpec] {
    static TAGS: OnceLock<Vec<CustomTagSpec>> = OnceLock::new();
    TAGS.get_or_init(|| {
        fret_base::CONTROL_TAGS
            .iter()
            .copied()
            .chain([
                fret_table::DATA_TABLE_TAG,
                fret_grid::DATA_GRID_TAG,
                fret_inspector::ModelInspectorParts::TAG_SPEC,
                fret_inspector::color::ColorPickerParts::STUDIO_TAG,
                fret_inspector::color::ColorPickerParts::tag("hdr_color_picker"),
                fret_inspector::asset::ASSET_PICKER_TAG,
            ])
            .chain(fret_datetime::mount::DATETIME_TAGS.iter().copied())
            .chain(crate::kit_tags::TAGS.iter().copied())
            .chain(fret_devtools::DevToolsParts::TAGS.iter().copied())
            .collect::<Vec<_>>()
    })
}

struct CatalogFiles<'a, Fs> {
    fs: &'a Fs,
    manifest: PathBuf,
    catalog: Option<PathBuf>,
    explicit_catalog: Option<String>,
    source: Option<&'a str>,
}

impl<Fs: PackageFs> PackageFs for CatalogFiles<'_, Fs> {
    fn list_dir(&self, dir: &str) -> Option<Vec<String>> {
        self.fs.list_dir(dir)
    }

    fn read_bytes(&self, path: &str) -> Option<Vec<u8>> {
        let file = Path::new(path);
        if self.catalog.as_deref() == Some(file) {
            return Some(self.source?.as_bytes().to_vec());
        }
        let bytes = self.fs.read_bytes(path)?;
        if file != self.manifest || self.explicit_catalog.is_none() {
            return Some(bytes);
        }
        let text = std::str::from_utf8(&bytes).ok()?;
        let Ok(mut manifest) = toml::from_str::<toml::Table>(text) else {
            // Leave invalid input to the package manifest diagnostics.
            return Some(bytes);
        };
        let controls = manifest
            .entry("controls".to_owned())
            .or_insert_with(|| toml::Value::Table(toml::Table::new()));
        let Some(controls) = controls.as_table_mut() else {
            return Some(bytes);
        };
        controls.insert(
            "catalog".into(),
            toml::Value::String(self.explicit_catalog.clone()?),
        );
        Some(toml::to_string(&manifest).ok()?.into_bytes())
    }

    fn is_symlink_escape(&self, path: &str) -> bool {
        if self.explicit_catalog.is_some() && self.catalog.as_deref() == Some(Path::new(path)) {
            return false;
        }
        self.fs.is_symlink_escape(path)
    }
}

#[cfg(test)]
mod tests {
    use super::controller_key;

    #[test]
    fn data_grid_and_grid_keep_distinct_controller_identities() {
        assert_eq!(controller_key("DataGrid"), controller_key("data_grid"));
        assert_eq!(controller_key("Grid"), controller_key("grid"));
        assert_ne!(controller_key("DataGrid"), controller_key("Grid"));
    }
}
