#![doc = include_str!("../README.md")]
#![forbid(unsafe_code)]

mod attributes;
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
    BlueprintError, BlueprintNode, SourceSpan, SymbolKind, UiBlueprint, VisibleBinding,
    asset::{AssetProvider, AssetUri, LoadOutcome, load_blueprint},
    patch::{CompiledModule, CustomTagSpec},
    schema::{DescriptorCatalog, EngineRegistryPins, EngineSchemaManifest},
};
use thiserror::Error;

use attributes::Attributes;
pub use manifest::{
    BindingManifest, BindingPath, BindingPayload, BindingPayloadField, DependencyPin,
    ParameterContract, ParameterMode, TemplateContract,
};
pub use symbol_index::{SymbolAnchor, write_symbol_index};

/// The 64-bit fingerprint of the module's linked host wire contracts.
pub type SchemaHash = u64;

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
    #[error("load imports through an AssetProvider before generating bindings ({span:?})")]
    UnresolvedImports { span: SourceSpan },
    #[error("conflicting extern declarations for {name:?}: {first:?} and {second:?}")]
    ConflictingExtern {
        name: String,
        first: SourceSpan,
        second: SourceSpan,
    },
    #[error("invalid Rust type {ty:?} for path {path:?}")]
    InvalidType { path: String, ty: String },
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
    let compiled = compile(blueprint.clone()).map_err(|error| compile_error(blueprint, error))?;
    let mut prepared = prepare(&compiled, options)?;
    let code = match options.target {
        TargetLanguage::Rust => {
            let (code, symbols) = render::code(
                options.module.as_deref(),
                compiled.documents(),
                &mut prepared,
            );
            prepared.manifest.symbols = symbols;
            code
        }
        target => push_constants::render_native(
            &prepared.paths.paths,
            options.module.as_deref(),
            prepared.manifest.schema_hash,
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
    paths: paths::Handles,
    actions: Vec<ActionHandle>,
    catalog: Vec<(&'static str, Vec<Name>)>,
    codec_code: String,
    codec_offsets: symbol_index::Offsets,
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
    let graph = compiled.type_graph();
    let bindings = root_bindings(blueprint);
    let mut helpers = Vec::new();
    for (group, tag, kind) in [
        ("Keyframes", "keyframes", "keyframes"),
        ("Constants", "@const", "constant"),
        ("Functions", "@fn", "function"),
        ("Contexts", "@context", "context"),
    ] {
        let nodes = visible_declarations(&bindings, tag);
        if !nodes.is_empty() {
            helpers.push((
                group,
                declaration_names(blueprint, &nodes, kind, options.edition)?,
            ));
        }
    }
    let mut codecs = types::Codecs::new(
        blueprint,
        graph,
        options.edition,
        &bindings,
        helpers.iter().map(|(group, _)| *group),
    );
    codecs.source_types()?;
    let manifest = match &options.entry {
        Some(entry) => compiled.manifest(entry)?,
        None => compiled.manifest_all()?,
    };
    let paths = paths::Handles::collect(blueprint, &manifest, graph, &mut codecs, options)?;

    let actions = actions(
        blueprint,
        graph,
        &mut codecs,
        &options.action_names,
        names(
            manifest
                .actions
                .iter()
                .map(|entry| entry.name.as_str())
                .collect(),
            Some(&options.action_names),
            "action",
            options.edition,
        )?,
    )?;
    let reachable: BTreeSet<_> = manifest
        .templates
        .iter()
        .map(|entry| paths::span_key(entry.span))
        .collect();
    let mut slots = BTreeSet::new();
    for node in blueprint.declarations("template") {
        if reachable.contains(&paths::span_key(node.span)) {
            collect_slots(&node.children, false, &mut slots);
        }
    }
    let templates: BTreeMap<_, _> = bindings
        .iter()
        .filter(|(binding, node)| {
            binding.kind == SymbolKind::Template
                && reachable.contains(&paths::span_key(node.span))
                && compiled.is_entry_template(binding.spelling)
        })
        .map(|(binding, node)| (binding.spelling, *node))
        .collect();
    let slots = names(slots, None, "slot", options.edition)?;
    let assets = names(
        manifest
            .assets
            .iter()
            .map(|entry| entry.name.as_str())
            .collect(),
        None,
        "asset",
        options.edition,
    )?;
    let mut manifest = BindingManifest::new(blueprint, &paths, &actions, &slots, &assets);
    manifest.schema_hash = compiled.host_schema_hash();
    manifest.engine_schema_digest = engine_digest;
    codecs.manifest_types(&mut manifest)?;
    let mut catalog = vec![
        (
            "Templates",
            declaration_names(blueprint, &templates, "template", options.edition)?,
        ),
        (
            "Themes",
            declaration_names(
                blueprint,
                &visible_declarations(&bindings, "theme"),
                "theme",
                options.edition,
            )?,
        ),
        ("Slots", slots),
        ("Assets", assets),
    ];
    catalog.extend(helpers);
    manifest.templates = templates
        .into_iter()
        .map(|(name, node)| {
            (
                name.to_owned(),
                TemplateContract::from_template(node, graph),
            )
        })
        .collect();
    let (codec_code, codec_offsets) = codecs.finish();
    Ok(Prepared {
        manifest,
        paths,
        actions,
        catalog,
        codec_code,
        codec_offsets,
    })
}

impl Prepared {
    fn abi_signatures(&self, options: &Options) -> BTreeMap<String, String> {
        let mut signatures = BTreeMap::new();
        if let Some(module) = &options.module {
            signatures.insert("module".into(), module.clone());
        }
        if let Some(digest) = &self.manifest.engine_schema_digest {
            signatures.insert("engine-schema".into(), digest.clone());
        }
        for (name, shape) in &self.manifest.type_signatures {
            signatures.insert(format!("type:{name}"), shape.clone());
        }
        for path in &self.paths.paths {
            signatures.insert(
                format!("path:{:?}:{:?}", path.base, path.channel),
                format!(
                    "{} {:?} writable={} scope={:?} codec={:?}",
                    path.name.ident,
                    path.ty.as_ref().map(paths::PathType::signature),
                    path.writable,
                    path.scope,
                    path.wire_codec,
                ),
            );
            if let Some(block) = &path.push_constants {
                signatures.insert(
                    format!("push-constants:{}", path.base),
                    block.signature(&path.name.ident),
                );
            }
        }
        for path in &self.paths.locals {
            signatures.insert(
                format!("local:{:?}:{:?}:{:?}", path.owner, path.state, path.channel),
                format!(
                    "{} {:?} writable={}",
                    path.name.constant,
                    path.ty.as_ref().map(paths::PathType::signature),
                    path.writable
                ),
            );
        }
        for action in &self.actions {
            signatures.insert(
                format!("action:{}", action.name.source),
                format!(
                    "{} {} {:?} codec={:?}",
                    action.name.ident,
                    action.variant,
                    action.payload.signature(),
                    action.wire_codec,
                ),
            );
        }
        for (name, template) in &self.manifest.templates {
            signatures.insert(format!("template:{name}"), format!("{template:?}"));
        }
        for (group, entries) in &self.catalog {
            for name in entries {
                signatures.insert(format!("{group}:{}", name.source), name.constant.clone());
            }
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

fn canonical_name<'a>(blueprint: &UiBlueprint, node: &'a BlueprintNode) -> Option<Cow<'a, str>> {
    Some(blueprint.canonical_name(node.span.file_id, node.arg(0)?.as_str()?))
}

fn root_bindings(blueprint: &UiBlueprint) -> Vec<(VisibleBinding<'_>, &BlueprintNode)> {
    let nodes: BTreeMap<_, _> = blueprint
        .declarations
        .iter()
        .map(|node| (paths::span_key(node.span), node))
        .collect();
    blueprint
        .visible_bindings(0)
        .into_iter()
        .filter_map(|binding| Some((binding, *nodes.get(&paths::span_key(binding.declaration))?)))
        .collect()
}

fn visible_declarations<'a>(
    bindings: &[(VisibleBinding<'a>, &'a BlueprintNode)],
    tag: &str,
) -> BTreeMap<&'a str, &'a BlueprintNode> {
    bindings
        .iter()
        .filter(|(_, node)| {
            node.tag == tag && (node.exported || matches!(tag, "theme" | "keyframes"))
        })
        .map(|(binding, node)| (binding.spelling, *node))
        .collect()
}

fn declaration_names(
    blueprint: &UiBlueprint,
    declarations: &BTreeMap<&str, &BlueprintNode>,
    kind: &'static str,
    edition: RustEdition,
) -> Result<Vec<Name>, Error> {
    let mut names = names(declarations.keys().copied().collect(), None, kind, edition)?;
    for name in &mut names {
        let node = declarations[name.source.as_str()];
        name.attributes = Attributes::new(blueprint, node);
        name.origins.extend(symbol_index::Origin::new(node));
    }
    Ok(names)
}

fn collect_slots<'a>(nodes: &'a [BlueprintNode], use_body: bool, slots: &mut BTreeSet<&'a str>) {
    for node in nodes {
        let name = match node.tag.as_str() {
            "slot" if !use_body => node.arg(0),
            "host_slot" => node.prop("key").or_else(|| node.prop("id")),
            _ => None,
        };
        if let Some(name) = name.and_then(|entry| entry.as_str()) {
            slots.insert(name);
        }
        collect_slots(&node.children, node.tag == "use", slots);
    }
}

fn compile_error(blueprint: &UiBlueprint, error: BlueprintError) -> Error {
    if error.message == "conflicting extern declarations" {
        let mut externs = blueprint.declarations("extern");
        if let Some(second) = externs.find(|node| node.span == error.span)
            && let Some(name) = second.arg(0).and_then(|entry| entry.as_str())
            && let Some(first) = blueprint
                .declarations("extern")
                .take_while(|node| node.span != second.span)
                .find(|node| node.arg(0).and_then(|entry| entry.as_str()) == Some(name))
        {
            return Error::ConflictingExtern {
                name: name.to_owned(),
                first: first.span,
                second: second.span,
            };
        }
    }
    error.into()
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

struct ActionHandle {
    name: Name,
    variant: String,
    payload: types::payload::Payload<types::Codec>,
    wire_codec: Option<String>,
}

fn actions<'a>(
    blueprint: &'a UiBlueprint,
    graph: &fret_data::schema::TypeGraph,
    codecs: &mut types::Codecs<'a>,
    overrides: &BTreeMap<String, String>,
    names: Vec<Name>,
) -> Result<Vec<ActionHandle>, Error> {
    let declarations = declarations_by_name(blueprint, "action");
    let mut used = BTreeMap::new();
    names
        .into_iter()
        .map(|mut name| {
            let origins = declarations.get(name.source.as_str());
            let declaration = origins.and_then(|nodes| nodes.last()).copied();
            if let Some(node) = declaration {
                name.attributes = Attributes::new(blueprint, node);
            }
            name.origins.extend(
                origins
                    .into_iter()
                    .flatten()
                    .copied()
                    .filter_map(symbol_index::Origin::new),
            );
            let alias = declaration
                .and_then(|node| node.arg(0)?.annotation.as_deref())
                .filter(|_| !overrides.contains_key(&name.source));
            let mut variant = pascal_case(alias.unwrap_or(&name.ident));
            if variant == "Self" {
                variant.push_str("Action");
            }
            unique(&mut used, "action variant", &name.source, &variant)?;
            let payload = codecs.payload(
                declaration.and_then(|node| graph.declaration_type(node.span)),
                declaration,
            )?;
            Ok(ActionHandle {
                name,
                variant,
                payload,
                wire_codec: declaration
                    .and_then(|node| node.prop("@codec")?.as_str())
                    .map(str::to_owned),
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
) -> BTreeMap<&'a str, Vec<&'a BlueprintNode>> {
    let mut declarations = BTreeMap::<_, Vec<_>>::new();
    for node in blueprint.declarations(tag) {
        if let Some(name) = node.arg(0).and_then(|entry| entry.as_str()) {
            declarations.entry(name).or_default().push(node);
        }
    }
    declarations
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
