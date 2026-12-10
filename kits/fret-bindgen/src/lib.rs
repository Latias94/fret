#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]

mod attributes;
mod host_bus;
mod manifest;
mod paths;
mod push_constants;
mod render;
mod rust_type;
mod symbol_index;
mod types;

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
    fs::{self, File},
    io::{self, Write},
    path::{Path, PathBuf},
    sync::atomic::{AtomicUsize, Ordering},
};

use fret_data::{
    BlueprintError, BlueprintNode, UiBlueprint,
    asset::{AssetProvider, AssetUri, LoadOutcome, load_blueprint},
    patch::{CompiledModule, CustomTagSpec},
    runtime::{BundleError, FretBundle},
    schema::{DescriptorCatalog, EngineRegistryPins, EngineSchemaManifest},
};
use thiserror::Error;

use attributes::Attributes;
pub use manifest::{
    BindingManifest, BindingPath, BindingPayload, BindingPayloadField, DependencyPin, EntryPort,
    EntryPortKind,
};
pub use symbol_index::{SymbolAnchor, write_symbol_index};

/// The complete ABI v1 fingerprint of an App bundle's five host bus tables.
pub type HostSchemaHash = [u8; 16];

/// Output language for one generation run.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum TargetLanguage {
    #[default]
    Rust,
    C99,
    Cpp20,
    CSharp,
}

/// Configures which handles are emitted and their Rust names and types.
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Rust bindings by default. The native targets emit fixed-layout read-only externs.
    pub target: TargetLanguage,
    /// Selects one exported entry for the Rust name catalog. The host bus is always App-wide.
    pub entry: Option<String>,
    /// Wraps the output in a public Rust module with this snake-case identifier.
    pub module: Option<String>,
    /// Extern overrides using Rust types with a `UiValueCodec` implementation.
    pub path_types: BTreeMap<String, String>,
    /// Field names for paths. Constants use the corresponding uppercase names.
    pub path_names: BTreeMap<String, String>,
    /// Field names for actions. These also determine the constant and enum variant names.
    pub action_names: BTreeMap<String, String>,
    /// Edition used to reserve Rust keywords in generated identifiers.
    pub edition: RustEdition,
    /// Additional tags recognized by the compiler. Supply the descriptors used by your runtime.
    pub custom_tags: Vec<CustomTagSpec>,
    /// If supplied, require these engine schema pins and embed their digest in the bindings.
    pub engine_schema: Option<EngineSchemaManifest>,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, PartialOrd, Ord)]
pub enum RustEdition {
    E2015,
    E2018,
    E2021,
    #[default]
    E2024,
}

/// Generated source and the deduplicated source documents that produced it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Generated {
    pub code: String,
    /// Sorted canonical URIs of the loaded source and its transitive imports.
    /// Empty for an inline blueprint parsed without a provider.
    pub dependencies: Vec<AssetUri>,
    pub manifest: BindingManifest,
}

impl Generated {
    /// Atomically writes changed bytes to the destination, following output symlinks.
    /// Identical content keeps its modification time.
    pub fn write_if_changed(&self, path: impl AsRef<Path>) -> io::Result<bool> {
        write_output(path.as_ref(), self.code.as_bytes())
    }

    /// Checks a checked-in file. Accepts LF and CRLF checkouts.
    pub fn assert_bindings_in_sync(&self, path: impl AsRef<Path>) -> Result<(), SyncError> {
        let path = path.as_ref();
        match fs::read_to_string(path) {
            Ok(code) if code == self.code || code.replace("\r\n", "\n") == self.code => Ok(()),
            Ok(_) => Err(SyncError::Drift(path.to_owned())),
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                Err(SyncError::Drift(path.to_owned()))
            }
            Err(error) => Err(error.into()),
        }
    }
}

#[derive(Debug, Error)]
pub enum SyncError {
    #[error(transparent)]
    Generate(#[from] Error),
    #[error(transparent)]
    Io(#[from] io::Error),
    #[error("generated bindings differ from {0:?}; regenerate with sync_bindings_file")]
    Drift(PathBuf),
}

/// Generates and atomically updates a checked-in bindings file, preserving identical bytes.
pub fn sync_bindings_file(
    blueprint: &UiBlueprint,
    options: &Options,
    path: impl AsRef<Path>,
) -> Result<bool, SyncError> {
    Ok(generate(blueprint, options)?.write_if_changed(path)?)
}

/// Verifies a checked-in bindings file without changing it.
pub fn assert_bindings_in_sync(
    blueprint: &UiBlueprint,
    options: &Options,
    path: impl AsRef<Path>,
) -> Result<(), SyncError> {
    generate(blueprint, options)?.assert_bindings_in_sync(path)
}

fn write_output(path: &Path, content: &[u8]) -> io::Result<bool> {
    let target = output_target(path)?;
    let path = target.as_ref();
    match fs::read(path) {
        Ok(bytes) if bytes == content => return Ok(false),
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
    let written = file.write_all(content);
    drop(file);
    let result = written.and_then(|()| fs::rename(&draft, path));
    if result.is_err() {
        let _ = fs::remove_file(draft);
    }
    result.map(|()| true)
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
    #[error(transparent)]
    Descriptor(#[from] fret_data::schema::DescriptorError),
    #[error("engine schema manifest mismatch: expected {expected}, linked {actual}")]
    EngineSchemaMismatch { expected: String, actual: String },
    #[error(transparent)]
    Bundle(#[from] BundleError),
    #[error("binding generation requires a compiled ABI v1 App")]
    MissingAppBundle,
    #[error("ABI v1 host metadata does not match the verified {0} table")]
    InvalidHostMetadata(&'static str),
    #[error("unknown exported entry component {0:?}")]
    UnknownEntry(String),
    #[error("invalid Rust type {ty:?} for path {path:?}")]
    InvalidType { path: String, ty: String },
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
    let compiled = compile(blueprint.clone())?;
    let mut prepared = prepare(&compiled, options)?;
    let code = match options.target {
        TargetLanguage::Rust => {
            let (code, symbols) =
                render::code(options.module.as_deref(), compiled.documents(), &prepared);
            prepared.manifest.symbols = symbols;
            code
        }
        target => push_constants::render_native(
            &prepared.paths,
            options.module.as_deref(),
            prepared.manifest.schema_hash,
            &prepared.manifest.entry_ports,
            target,
        )?,
    };
    Ok(Generated {
        code,
        dependencies: prepared
            .manifest
            .dependencies
            .iter()
            .map(|pin| pin.uri.clone())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect(),
        manifest: prepared.manifest,
    })
}

/// Computes stable signatures for the generated host API of an already linked module.
/// Use the same options for both sides of an ABI comparison.
/// `custom_tags` is only used when linking. If `engine_schema` is supplied, it
/// must match the linked descriptors of both modules and the runtime's registry pins.
/// Source revisions and presentation-only edits do not affect these signatures.
pub fn abi_signatures(
    compiled: &CompiledModule,
    options: &Options,
) -> Result<BTreeMap<String, String>, Error> {
    let prepared = prepare(compiled, options)?;
    Ok(prepared.abi_signatures(options))
}

struct Prepared {
    manifest: BindingManifest,
    paths: Vec<paths::PathHandle>,
    actions: Vec<ActionHandle>,
    entries: Vec<Name>,
    bus_signatures: BTreeMap<String, String>,
    codec_code: String,
}

fn prepare(compiled: &CompiledModule, options: &Options) -> Result<Prepared, Error> {
    let blueprint = compiled.documents();
    if let Some(module) = &options.module
        && !is_identifier(module, options.edition)
    {
        return Err(Error::InvalidIdentifier {
            kind: "module",
            name: module.clone(),
            identifier: module.clone(),
        });
    }

    let engine_digest = options
        .engine_schema
        .as_ref()
        .map(|expected| check_engine_schema(compiled, expected))
        .transpose()?;
    let bundle = FretBundle::from_fretb(
        compiled.fretb_bytes().ok_or(Error::MissingAppBundle)?,
        &Default::default(),
    )?;
    let bus = host_bus::HostBus::read(&bundle)?;
    let mut codecs = types::Codecs::new(compiled, &bundle, options.edition);
    let paths = paths::collect(compiled, &bus, &mut codecs, options)?;
    let actions = actions(compiled, bus.public_action_count, &mut codecs, options)?;
    let declarations: BTreeMap<_, _> = blueprint
        .declarations("component")
        .filter_map(|node| Some((node.arg(0)?.as_str()?, node)))
        .collect();
    let entry_sources: Vec<&str> = compiled
        .entry_template_names()
        .into_iter()
        .filter(|name| {
            declarations
                .get(name)
                .is_none_or(|node| node.exported && node.prop("@export-package").is_none())
        })
        .filter(|name| options.entry.as_deref().is_none_or(|entry| entry == *name))
        .collect();
    if let Some(entry) = &options.entry
        && entry_sources.is_empty()
    {
        return Err(Error::UnknownEntry(entry.clone()));
    }
    let mut entries = BTreeMap::new();
    let entries = entry_sources
        .into_iter()
        .map(|source| {
            let mut name = name(source, source, None, "entry", options.edition, &mut entries)?;
            if let Some(node) = declarations.get(source) {
                name.annotate(blueprint, node);
            }
            Ok(name)
        })
        .collect::<Result<Vec<_>, Error>>()?;
    let mut manifest = BindingManifest::new(blueprint, &paths, &actions);
    manifest.schema_hash = bundle.header().binding_hash;
    manifest.engine_schema_digest = engine_digest;
    manifest.entry_ports = bus.entry_ports;
    let codec_code = codecs.finish(&mut manifest);
    Ok(Prepared {
        manifest,
        paths,
        actions,
        entries,
        bus_signatures: bus.signatures,
        codec_code,
    })
}

impl Prepared {
    fn abi_signatures(&self, options: &Options) -> BTreeMap<String, String> {
        let mut signatures = self.bus_signatures.clone();
        if let Some(module) = &options.module {
            signatures.insert("module".into(), module.clone());
        }
        if let Some(digest) = &self.manifest.engine_schema_digest {
            signatures.insert("engine-schema".into(), digest.clone());
        }
        for (name, shape) in &self.manifest.type_signatures {
            signatures.insert(format!("type:{name}"), shape.clone());
        }
        for path in &self.paths {
            signatures.insert(
                format!("path:{}", path.name.source),
                format!(
                    "{} {} writable={}",
                    path.name.ident,
                    path.ty.signature(),
                    path.writable
                ),
            );
            if let Some(block) = &path.push_constants {
                signatures.insert(
                    format!("push-constants:{}", path.name.source),
                    block.signature(&path.name.ident),
                );
            }
        }
        for action in &self.actions {
            signatures.insert(
                format!("action:{}", action.name.source),
                format!(
                    "{} {} {:?}",
                    action.name.ident,
                    action.variant,
                    action.payload.signature(),
                ),
            );
        }
        for name in &self.entries {
            signatures.insert(format!("entry:{}", name.source), name.constant.clone());
        }
        signatures
    }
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

fn check_engine_schema(
    compiled: &fret_data::patch::CompiledModule,
    expected: &EngineSchemaManifest,
) -> Result<String, Error> {
    expected.validate()?;
    let pins = EngineRegistryPins {
        intrinsics: expected.intrinsics.clone(),
        codecs: expected.codecs.clone(),
        directives: expected.directives.clone(),
        capabilities: expected.capabilities.clone(),
        reflection: expected.reflection.clone(),
    };
    let actual = compiled.engine_schema_manifest(expected.engine_contract, pins)?;
    let digest = expected.digest();
    if actual != *expected {
        return Err(Error::EngineSchemaMismatch {
            expected: digest,
            actual: actual.digest(),
        });
    }
    Ok(digest)
}

struct Name {
    source: String,
    ident: String,
    constant: String,
    attributes: Attributes,
    origins: Vec<symbol_index::Origin>,
}

impl Name {
    fn annotate(&mut self, blueprint: &UiBlueprint, node: &BlueprintNode) {
        self.attributes = Attributes::new(blueprint, node);
        self.origins.extend(symbol_index::Origin::new(node));
    }
}

struct ActionHandle {
    name: Name,
    variant: String,
    payload: types::payload::Payload<types::Codec>,
}

fn actions(
    compiled: &CompiledModule,
    public_count: usize,
    codecs: &mut types::Codecs<'_>,
    options: &Options,
) -> Result<Vec<ActionHandle>, Error> {
    let blueprint = compiled.documents();
    let declarations = declarations_by_name(blueprint, "action");
    let public: BTreeMap<_, _> = declarations
        .keys()
        .filter_map(|&name| {
            let desc = compiled.action_descriptor(name)?;
            host_bus::action_is_public(desc.flags).then_some((name, desc))
        })
        .collect();
    if public.len() != public_count {
        return Err(Error::InvalidHostMetadata("action"));
    }
    let names = names(
        public.keys().copied().collect(),
        Some(&options.action_names),
        "action",
        options.edition,
    )?;
    let mut used = BTreeMap::new();
    names
        .into_iter()
        .map(|mut name| {
            if let Some(node) = declarations.get(name.source.as_str()) {
                name.annotate(blueprint, node);
            }
            let mut variant = pascal_case(&name.ident);
            if variant == "Self" {
                variant.push_str("Action");
            }
            unique(&mut used, "action variant", &name.source, &variant)?;
            let ty = compiled.bundle_action_type(&name.source);
            let desc = public[name.source.as_str()];
            if ty.is_none() != (desc.payload_layout_hash == 0) {
                return Err(Error::InvalidHostMetadata("action payload"));
            }
            let payload = codecs.payload(ty, &variant)?;
            Ok(ActionHandle {
                name,
                variant,
                payload,
            })
        })
        .collect()
}

fn pascal_case(name: &str) -> String {
    let mut ident = String::new();
    for word in name
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
    {
        let (first, rest) = word.split_at(1);
        ident.push_str(&first.to_ascii_uppercase());
        ident.push_str(rest);
    }
    if ident.is_empty() || ident.starts_with(|ch: char| ch.is_ascii_digit()) {
        ident.insert_str(0, "Binding");
    }
    ident
}

fn declarations_by_name<'a>(
    blueprint: &'a UiBlueprint,
    tag: &str,
) -> BTreeMap<&'a str, &'a BlueprintNode> {
    blueprint
        .declarations(tag)
        .filter_map(|node| Some((node.arg(0)?.as_str()?, node)))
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
        None => default_identifier(hint, edition),
    };
    unique(used, kind, source, &ident)?;
    let constant = ident.to_ascii_uppercase();
    Ok(Name {
        source: source.to_owned(),
        ident,
        constant,
        attributes: Attributes::default(),
        origins: Vec::new(),
    })
}

fn type_identifier(name: &str) -> String {
    let mut ident = pascal_case(name);
    if ident == "Self" {
        ident.push('_');
    }
    ident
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
    !rust_type::is_keyword(ident, edition)
        && !ident.starts_with(|ch: char| ch.is_ascii_digit())
        && ident.bytes().any(|byte| byte.is_ascii_alphanumeric())
        && ident
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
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
            manifest: BindingManifest::default(),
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
