#![doc = include_str!("../README.md")]

mod paths;
mod render;

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Write},
    path::Path,
    sync::atomic::{AtomicUsize, Ordering},
};

use fret_data::{
    BlueprintError, BlueprintNode, PropExpr, SourceSpan, UiBlueprint, UiValue,
    asset::{AssetProvider, AssetUri, LoadOutcome, load_blueprint},
    patch::CustomTagSpec,
    schema::DescriptorCatalog,
};
use thiserror::Error;

/// Configures which handles are emitted and their Rust names and types.
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Canonical template name to generate for. `None` describes the whole document.
    pub entry: Option<String>,
    /// Wraps the output in a public Rust module with this snake-case identifier.
    pub module: Option<String>,
    /// Rust types with a `UiValueCodec` implementation. Instance state uses `local:Template::state`.
    pub path_types: BTreeMap<String, String>,
    /// Field names for paths. Constants use the corresponding uppercase names.
    pub path_names: BTreeMap<String, String>,
    /// Field names for actions. These also determine the constant and enum variant names.
    pub action_names: BTreeMap<String, String>,
    /// Edition used to reserve Rust keywords in generated identifiers.
    pub edition: RustEdition,
    /// Additional tags recognized by the compiler. Supply the descriptors used by your runtime.
    pub custom_tags: Vec<CustomTagSpec>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum RustEdition {
    E2015,
    E2018,
    E2021,
    #[default]
    E2024,
}

/// Rust source and the deduplicated source documents that produced it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Generated {
    pub code: String,
    /// Sorted canonical URIs of the loaded source and its transitive imports.
    /// Empty for an inline blueprint parsed without a provider.
    pub dependencies: Vec<AssetUri>,
}

impl Generated {
    /// Atomically writes changed bytes to the destination, following output symlinks.
    /// Identical content keeps its modification time.
    pub fn write_if_changed(&self, path: impl AsRef<Path>) -> io::Result<bool> {
        let target = output_target(path.as_ref())?;
        let path = target.as_ref();
        match fs::read(path) {
            Ok(bytes) if bytes == self.code.as_bytes() => return Ok(false),
            Ok(_) => {}
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
        let parent = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        fs::create_dir_all(parent)?;
        static NEXT_DRAFT: AtomicUsize = AtomicUsize::new(0);
        let (draft, mut file) = loop {
            let sequence = NEXT_DRAFT.fetch_add(1, Ordering::Relaxed);
            let name = format!(".fret-bindgen-{}-{sequence}.tmp", std::process::id());
            if path
                .file_name()
                .is_some_and(|target| target.eq_ignore_ascii_case(&name))
            {
                continue;
            }
            let draft = parent.join(name);
            match File::create_new(&draft) {
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => continue,
                result => break (draft, result?),
            }
        };
        let written = file.write_all(self.code.as_bytes());
        drop(file);
        let result = written.and_then(|()| fs::rename(&draft, path));
        if result.is_err() {
            let _ = fs::remove_file(draft);
        }
        result.map(|()| true)
    }
}

fn output_target(path: &Path) -> io::Result<Cow<'_, Path>> {
    let mut path = Cow::Borrowed(path);
    for _ in 0..=40 {
        match fs::symlink_metadata(path.as_ref()) {
            Ok(metadata) if metadata.is_symlink() => {
                let target = fs::read_link(path.as_ref())?;
                path = Cow::Owned(path.with_file_name(target));
            }
            Ok(_) => return Ok(path),
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(path),
            Err(error) => return Err(error),
        }
    }
    Err(io::Error::other("too many symlinks in the output path"))
}

#[derive(Debug, Error)]
pub enum Error {
    #[error(transparent)]
    Blueprint(#[from] BlueprintError),
    #[error("load imports through an AssetProvider before generating bindings ({span:?})")]
    UnresolvedImports { span: SourceSpan },
    #[error("conflicting extern declarations for {name:?}: {first:?} and {second:?}")]
    ConflictingExtern {
        name: String,
        first: SourceSpan,
        second: SourceSpan,
    },
    #[error("invalid Rust type {ty:?} for path {path:?}: {source}")]
    InvalidType {
        path: String,
        ty: String,
        source: syn::Error,
    },
    #[error("vector component {path:?} requires f32 or f64, got {ty:?}")]
    InvalidChannelType { path: String, ty: String },
    #[error("invalid snake-case identifier {identifier:?} for {kind} {name:?}")]
    InvalidIdentifier {
        kind: &'static str,
        name: String,
        identifier: String,
    },
    #[error("{kind} names {first:?} and {second:?} both map to {identifier:?}")]
    NameCollision {
        kind: &'static str,
        first: String,
        second: String,
        identifier: String,
    },
    #[error("the manifest has no {kind} named {name:?} for this override")]
    UnusedOverride { kind: &'static str, name: String },
    #[error("more than one override for vector component {path:?}")]
    DuplicateOverride { path: String },
}

/// Generates Rust handles for a single document or a blueprint with loaded imports.
pub fn generate(blueprint: &UiBlueprint, options: &Options) -> Result<Generated, Error> {
    generate_with(blueprint, options, |blueprint| {
        blueprint.compile(&options.custom_tags)
    })
}

/// Generates bindings using a descriptor catalog locked to qualified runtime registrations.
pub fn generate_with_descriptor_catalog(
    blueprint: &UiBlueprint,
    options: &Options,
    catalog: &DescriptorCatalog,
    registrations: &[(&'static str, CustomTagSpec)],
) -> Result<Generated, Error> {
    generate_with(blueprint, options, |blueprint| {
        blueprint.compile_with_descriptor_catalog(catalog, registrations)
    })
}

fn generate_with(
    blueprint: &UiBlueprint,
    options: &Options,
    compile: impl FnOnce(
        UiBlueprint,
    )
        -> Result<std::sync::Arc<fret_data::patch::CompiledModule>, BlueprintError>,
) -> Result<Generated, Error> {
    if blueprint.dependencies.is_empty()
        && let Some(import) = blueprint.declarations("import").next().or_else(|| {
            blueprint
                .declarations("theme")
                .flat_map(|theme| &theme.children)
                .find(|node| node.tag == "import")
        })
    {
        return Err(Error::UnresolvedImports { span: import.span });
    }
    if let Some(module) = &options.module
        && !is_identifier(module, options.edition)
    {
        return Err(Error::InvalidIdentifier {
            kind: "module",
            name: module.clone(),
            identifier: module.clone(),
        });
    }

    let externs = extern_contracts(blueprint)?;
    let compiled = compile(blueprint.clone())?;
    let manifest = match &options.entry {
        Some(entry) => compiled.manifest(entry)?,
        None => compiled.manifest_all()?,
    };
    let paths = paths::Handles::collect(blueprint, &manifest, &externs, options)?;

    let actions = actions(names(
        manifest
            .actions
            .iter()
            .map(|entry| entry.name.as_str())
            .collect(),
        Some(&options.action_names),
        "action",
        options.edition,
    )?)?;
    let reachable: BTreeSet<_> = manifest
        .templates
        .iter()
        .map(|entry| paths::span_key(entry.span))
        .collect();
    let mut templates = BTreeSet::new();
    let mut slots = BTreeSet::new();
    for node in blueprint.declarations("template") {
        if reachable.contains(&paths::span_key(node.span)) {
            if (node.span.file_id == 0 || node.exported || blueprint.dependencies.is_empty())
                && let Some(name) = canonical_name(blueprint, node)
                && compiled.is_entry_template(&name)
            {
                templates.insert(name);
            }
            collect_slots(&node.children, false, &mut slots);
        }
    }
    let themes: BTreeSet<_> = blueprint
        .declarations("theme")
        .filter_map(|node| canonical_name(blueprint, node))
        .collect();
    let catalog = [
        (
            "Templates",
            names(
                templates.iter().map(Cow::as_ref).collect(),
                None,
                "template",
                options.edition,
            )?,
        ),
        (
            "Themes",
            names(
                themes.iter().map(Cow::as_ref).collect(),
                None,
                "theme",
                options.edition,
            )?,
        ),
        ("Slots", names(slots, None, "slot", options.edition)?),
        (
            "Assets",
            names(
                manifest
                    .assets
                    .iter()
                    .map(|entry| entry.name.as_str())
                    .collect(),
                None,
                "asset",
                options.edition,
            )?,
        ),
    ];
    let dependencies: BTreeSet<_> = blueprint
        .dependencies
        .iter()
        .map(|dep| dep.uri.clone())
        .collect();
    Ok(Generated {
        code: render::code(options.module.as_deref(), &paths, &actions, &catalog),
        dependencies: dependencies.into_iter().collect(),
    })
}

/// Loads a document and its imports before generating handles. Returns `None` while assets are pending.
pub fn generate_with_provider(
    provider: &mut dyn AssetProvider,
    root: &AssetUri,
    options: &Options,
) -> Result<Option<Generated>, Error> {
    match load_blueprint(provider, root)? {
        LoadOutcome::Ready(blueprint) => generate(&blueprint, options).map(Some),
        LoadOutcome::Pending { .. } => Ok(None),
    }
}

fn canonical_name<'a>(blueprint: &UiBlueprint, node: &'a BlueprintNode) -> Option<Cow<'a, str>> {
    Some(blueprint.canonical_name(node.span.file_id, node.arg(0)?.as_str()?))
}

fn collect_slots<'a>(nodes: &'a [BlueprintNode], use_body: bool, slots: &mut BTreeSet<&'a str>) {
    for node in nodes {
        let name = match node.tag.as_str() {
            "slot" if !use_body => node.arg(0),
            "host_slot" => node.prop("id"),
            _ => None,
        };
        if let Some(name) = name.and_then(|entry| entry.as_str()) {
            slots.insert(name);
        }
        collect_slots(&node.children, node.tag == "use", slots);
    }
}

struct Extern {
    kind: &'static str,
    ty: Option<&'static str>,
    read_only: bool,
    span: SourceSpan,
}

fn extern_contracts(blueprint: &UiBlueprint) -> Result<BTreeMap<&str, Extern>, Error> {
    let mut contracts = BTreeMap::<_, Extern>::new();
    for node in blueprint.declarations("extern") {
        let name = node
            .arg(0)
            .and_then(|entry| entry.as_str())
            .ok_or_else(|| BlueprintError::new(node.span, "expected an extern path name"))?;
        let entry = node
            .arg(1)
            .ok_or_else(|| BlueprintError::new(node.span, "expected an extern type"))?;
        let (kind, ty) = entry.as_str().and_then(extern_kind).ok_or_else(|| {
            BlueprintError::new(
                entry.span,
                format!("unknown extern value kind for {name:?}"),
            )
        })?;
        let read_only = node
            .prop("read-only")
            .is_some_and(|entry| matches!(entry.value, PropExpr::Literal(UiValue::Bool(true))));
        if let Some(first) = contracts.get(name) {
            if (first.kind, first.read_only) != (kind, read_only) {
                return Err(Error::ConflictingExtern {
                    name: name.to_owned(),
                    first: first.span,
                    second: node.span,
                });
            }
        } else {
            contracts.insert(
                name,
                Extern {
                    kind,
                    ty,
                    read_only,
                    span: node.span,
                },
            );
        }
    }
    Ok(contracts)
}

fn extern_kind(kind: &str) -> Option<(&'static str, Option<&'static str>)> {
    Some(match kind {
        "bool" => ("bool", Some("::core::primitive::bool")),
        "i32" => ("i32", Some("::core::primitive::i32")),
        "int" | "i64" => ("i64", Some("::core::primitive::i64")),
        "u64" => ("u64", Some("::core::primitive::u64")),
        "f32" => ("f32", Some("::core::primitive::f32")),
        "float" | "f64" => ("f64", Some("::core::primitive::f64")),
        "string" | "str" => ("string", Some("::std::sync::Arc<::core::primitive::str>")),
        "vec2" => ("vec2", Some("[::core::primitive::f32; 2]")),
        "vec3" => ("vec3", Some("[::core::primitive::f32; 3]")),
        "vec4" => ("vec4", Some("[::core::primitive::f32; 4]")),
        "color" => ("color", Some("::fret_render::Color")),
        "length" => ("length", Some("::fret_core::layout::Length")),
        "texture" => ("texture", Some("::fret_render::TextureId")),
        "null" => ("null", None),
        "list" => ("list", None),
        "object" => ("object", None),
        _ => return None,
    })
}

struct Name {
    source: String,
    ident: String,
    constant: String,
}

struct ActionHandle {
    name: Name,
    variant: String,
}

fn actions(names: Vec<Name>) -> Result<Vec<ActionHandle>, Error> {
    let mut used = BTreeMap::new();
    names
        .into_iter()
        .map(|name| {
            let mut variant = String::new();
            for word in name.ident.split('_').filter(|word| !word.is_empty()) {
                let (first, rest) = word.split_at(1);
                variant.push_str(&first.to_ascii_uppercase());
                variant.push_str(rest);
            }
            if variant.starts_with(|ch: char| ch.is_ascii_digit()) {
                variant.insert_str(0, "Binding");
            } else if variant == "Self" {
                variant.push_str("Action");
            }
            unique(&mut used, "action variant", &name.source, &variant)?;
            Ok(ActionHandle { name, variant })
        })
        .collect()
}

fn names(
    names: BTreeSet<&str>,
    overrides: Option<&BTreeMap<String, String>>,
    kind: &'static str,
    edition: RustEdition,
) -> Result<Vec<Name>, Error> {
    if let Some(overrides) = overrides {
        validate_overrides(overrides, &names, kind)?;
    }
    let mut used = BTreeMap::new();
    names
        .into_iter()
        .map(|source| {
            name(
                source,
                source,
                overrides.and_then(|map| map.get(source)),
                kind,
                edition,
                &mut used,
            )
        })
        .collect()
}

fn name(
    source: &str,
    hint: &str,
    rename: Option<&String>,
    kind: &'static str,
    edition: RustEdition,
    used: &mut BTreeMap<String, String>,
) -> Result<Name, Error> {
    let ident = match rename {
        Some(ident) if is_identifier(ident, edition) => ident.clone(),
        Some(ident) => {
            return Err(Error::InvalidIdentifier {
                kind,
                name: source.to_owned(),
                identifier: ident.clone(),
            });
        }
        None if kind == "path" && source.starts_with('$') => {
            default_identifier(&format!("token {hint}"), edition)
        }
        None => default_identifier(hint, edition),
    };
    unique(used, kind, source, &ident)?;
    let constant = ident.to_ascii_uppercase();
    Ok(Name {
        source: source.to_owned(),
        ident,
        constant,
    })
}

fn unique(
    used: &mut BTreeMap<String, String>,
    kind: &'static str,
    name: &str,
    ident: &str,
) -> Result<(), Error> {
    if let Some(first) = used.insert(ident.to_owned(), name.to_owned()) {
        return Err(Error::NameCollision {
            kind,
            first,
            second: name.to_owned(),
            identifier: ident.to_owned(),
        });
    }
    Ok(())
}

fn validate_overrides(
    overrides: &BTreeMap<String, String>,
    names: &BTreeSet<&str>,
    kind: &'static str,
) -> Result<(), Error> {
    if let Some(name) = overrides.keys().find(|name| !names.contains(name.as_str())) {
        return Err(Error::UnusedOverride {
            kind,
            name: name.clone(),
        });
    }
    Ok(())
}

fn default_identifier(name: &str, edition: RustEdition) -> String {
    let ident = name
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("_")
        .to_ascii_lowercase();
    if ident.is_empty() {
        return "binding".to_owned();
    }
    if ident.starts_with(|ch: char| ch.is_ascii_digit()) {
        return format!("binding_{ident}");
    }
    if !is_identifier(&ident, edition) {
        return format!("{ident}_");
    }
    ident
}

fn is_identifier(ident: &str, edition: RustEdition) -> bool {
    !(ident == "gen" && edition >= RustEdition::E2024)
        && ident.bytes().any(|byte| byte.is_ascii_alphanumeric())
        && ident
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        && (syn::parse_str::<syn::Ident>(ident).is_ok()
            || edition == RustEdition::E2015 && matches!(ident, "async" | "await" | "dyn"))
}

#[cfg(all(test, unix))]
mod tests {
    use std::os::unix::fs::symlink;

    use super::*;

    #[test]
    fn write_if_changed_updates_the_target_of_a_symlink_chain_in_place() {
        let directory = tempfile::tempdir().unwrap();
        let root = directory.path();
        fs::create_dir(root.join("nested")).unwrap();
        let output = root.join("bindings.rs");
        let link = root.join("nested/second.rs");
        let target = root.join("actual.rs");
        fs::write(&target, "previous output").unwrap();
        symlink("nested/second.rs", &output).unwrap();
        symlink("../actual.rs", &link).unwrap();
        let generated = Generated {
            code: "new output".into(),
            dependencies: Vec::new(),
        };

        assert!(generated.write_if_changed(&output).unwrap());
        assert_eq!(fs::read_to_string(&target).unwrap(), generated.code);
        assert_eq!(
            fs::read_link(&output).unwrap(),
            Path::new("nested/second.rs")
        );
        assert_eq!(fs::read_link(&link).unwrap(), Path::new("../actual.rs"));
        assert!(!generated.write_if_changed(&output).unwrap());
    }
}
