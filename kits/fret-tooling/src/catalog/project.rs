use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    io,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock},
};

use super::{build_standard_catalog, load_descriptor_catalog_json};
use fret_data::{
    ValueKind,
    patch::CustomTagSpec,
    schema::{
        ControlPortSpec, DescriptorCatalog, PartPlacement, PartSpec, Placement, PortKind, PropSpec,
        PropType, TagDescriptor,
    },
};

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

/// An immutable authoring catalog and corresponding data-only preview registrations.
#[derive(Clone, Debug)]
pub struct ProjectCatalog {
    controls: Arc<ProjectControls>,
    path: Option<PathBuf>,
}

#[derive(Debug)]
struct ProjectControls {
    descriptors: DescriptorCatalog,
    tags: Vec<CustomTagSpec>,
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
        STANDARD.get_or_init(|| {
            let tags = fret_base::CONTROL_TAGS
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
                .collect::<Vec<_>>();
            Self {
                controls: Arc::new(ProjectControls {
                    descriptors: build_standard_catalog(&tags),
                    tags,
                    digest: None,
                }),
                path: None,
            }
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
        let mut tags = standard.tags().to_vec();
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
        for descriptor in supplied.iter() {
            tags.push(
                runtime_tag(descriptor)
                    .map_err(|error| ProjectCatalogError::new(&path, "E608", error))?,
            );
        }
        Ok(Self {
            controls: Arc::new(ProjectControls {
                descriptors,
                tags,
                digest: Some(crate::sha256(source.as_bytes())),
            }),
            path: Some(path),
        })
    }

    pub fn descriptors(&self) -> &DescriptorCatalog {
        &self.controls.descriptors
    }

    pub fn tags(&self) -> &[CustomTagSpec] {
        &self.controls.tags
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

pub(crate) fn controller_key(name: &str) -> String {
    let name = match name {
        "base_button" => "button",
        _ => name,
    };
    name.chars()
        .filter(|character| *character != '_')
        .map(|character| character.to_ascii_lowercase())
        .collect()
}

fn kind(name: &str) -> PropType {
    let name = name.strip_suffix('?').unwrap_or(name);
    match name {
        "Bool" => PropType::Bool,
        "Int" => PropType::Value(ValueKind::I64),
        "u64" => PropType::Value(ValueKind::U64),
        "Number" | "Ratio" | "RatioScale" => PropType::Value(ValueKind::F64),
        "String" => PropType::Value(ValueKind::Str),
        "Length" => PropType::Length,
        "Color" => PropType::Color,
        list if list.starts_with("List<") => PropType::Value(ValueKind::List),
        _ => PropType::Any,
    }
}

#[derive(Default)]
struct RuntimeMetadata {
    names: BTreeSet<&'static str>,
    properties: Vec<&'static [PropSpec]>,
    parts: Vec<&'static [PartSpec]>,
    ports: Vec<&'static [ControlPortSpec]>,
    routes: Vec<&'static [&'static str]>,
}

impl RuntimeMetadata {
    fn name(&mut self, name: &str) -> &'static str {
        if let Some(&name) = self.names.get(name) {
            return name;
        }
        let name = Box::leak(name.to_owned().into_boxed_str());
        self.names.insert(name);
        name
    }

    fn routes(&mut self, part: &fret_data::schema::PartDescriptor) -> &'static [&'static str] {
        let routes = part.routes.iter().map(|route| self.name(route)).collect();
        intern_slice(&mut self.routes, routes)
    }
}

fn intern_slice<T: PartialEq>(slices: &mut Vec<&'static [T]>, value: Vec<T>) -> &'static [T] {
    if value.is_empty() {
        return &[];
    }
    if let Some(&existing) = slices.iter().find(|&&slice| slice == value) {
        return existing;
    }
    let value = Box::leak(value.into_boxed_slice());
    slices.push(value);
    value
}

fn runtime_tag(descriptor: &TagDescriptor) -> Result<CustomTagSpec, &'static str> {
    // TagSpec copies share static metadata with live mounts. Keep the registrations
    // in each snapshot and intern only the immutable data required by that ABI.
    static METADATA: OnceLock<Mutex<RuntimeMetadata>> = OnceLock::new();
    let mut metadata = METADATA
        .get_or_init(Mutex::default)
        .lock()
        .map_err(|_| "control registration cache is unavailable")?;
    let properties = descriptor
        .properties
        .iter()
        .map(|property| PropSpec {
            name: metadata.name(&property.key),
            kind: kind(&property.kind),
            required: property.required,
        })
        .collect::<Vec<_>>();
    let parts = descriptor
        .parts
        .iter()
        .filter_map(|part| {
            let mut parent = || metadata.name(part.parent.as_deref().unwrap_or_default());
            let placement = match part.placement {
                Placement::Root => return None,
                Placement::Descendant => PartPlacement::Descendant,
                Placement::Child => PartPlacement::DirectChild,
                Placement::DescendantOf => PartPlacement::DescendantOf(parent()),
                Placement::ChildOrChildOf => PartPlacement::DirectChildOrChildOf(parent()),
            };
            Some(PartSpec {
                name: metadata.name(&part.id),
                min_count: part.min as usize,
                max_count: part.max.map(|maximum| maximum as usize),
                required_when: part
                    .required_when
                    .as_deref()
                    .map(|name| metadata.name(name)),
                placement,
                live_bindings: false,
                paired_key: part.pair.as_deref().map(|name| metadata.name(name)),
                role: part.role,
                routes: metadata.routes(part),
            })
        })
        .collect::<Vec<_>>();
    let ports = descriptor
        .ports
        .iter()
        .map(|port| ControlPortSpec {
            phase: port.phase,
            name: metadata.name(&port.property),
            default_prop: port.default.as_deref().map(|name| metadata.name(name)),
            request_action: port.request.as_deref().map(|name| metadata.name(name)),
            kind: match properties
                .iter()
                .find(|property| property.name == port.property)
                .map(|property| property.kind)
            {
                Some(PropType::Bool) => PortKind::Bool,
                Some(PropType::Value(ValueKind::Str)) => PortKind::String,
                Some(PropType::Value(ValueKind::I64 | ValueKind::U64 | ValueKind::F64)) => {
                    PortKind::Number
                }
                _ => PortKind::Value,
            },
        })
        .collect::<Vec<_>>();
    let mut tag = CustomTagSpec::new(metadata.name(&descriptor.key.to_ascii_lowercase()), &[])
        .with_properties(intern_slice(&mut metadata.properties, properties))
        .with_parts(intern_slice(&mut metadata.parts, parts))
        .with_control_metadata(intern_slice(&mut metadata.ports, ports), &[])
        .with_projected_contract(metadata.name(&descriptor.package), descriptor.contract);
    if let Some(root) = descriptor
        .parts
        .iter()
        .find(|part| part.placement == Placement::Root)
    {
        tag = tag.with_root_part(root.role, metadata.routes(root));
    }
    Ok(tag)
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
