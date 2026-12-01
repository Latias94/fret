#![doc = include_str!("../README.md")]

mod render;

use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
};

use fret_data::{
    BlueprintError, BlueprintNode, PropExpr, SourceSpan, UiBlueprint, UiValue,
    asset::{AssetProvider, AssetUri, LoadOutcome, load_blueprint},
};
use quote::ToTokens;
use thiserror::Error;

/// Configures which handles are emitted and their Rust names and types.
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// Canonical template name to generate for. `None` describes the whole document.
    pub entry: Option<String>,
    /// Wraps the output in a public Rust module with this snake-case identifier.
    pub module: Option<String>,
    /// Rust types with a `UiValueCodec` implementation, keyed by canonical path name.
    pub path_types: BTreeMap<String, String>,
    /// Field names for paths. Constants use the corresponding uppercase names.
    pub path_names: BTreeMap<String, String>,
    /// Field names for actions. These also determine the constant and enum variant names.
    pub action_names: BTreeMap<String, String>,
}

/// Rust source and the deduplicated source documents that produced it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Generated {
    pub code: String,
    /// Sorted canonical URIs of the loaded source and its transitive imports.
    /// Empty for an inline blueprint parsed without a provider.
    pub dependencies: Vec<AssetUri>,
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
        && !is_identifier(module)
    {
        return Err(Error::InvalidIdentifier {
            kind: "module",
            name: module.clone(),
            identifier: module.clone(),
        });
    }

    let externs = extern_contracts(blueprint)?;
    let manifest = match &options.entry {
        Some(entry) => blueprint.clone().compile(&[])?.manifest(entry)?,
        None => blueprint.extract_manifest()?,
    };
    let writes: BTreeSet<_> = manifest
        .write_paths
        .iter()
        .filter(|entry| !entry.instance_local)
        .map(|entry| entry.name.as_str())
        .collect();
    let path_names: BTreeSet<_> = manifest
        .read_paths
        .iter()
        .filter(|entry| !entry.instance_local)
        .map(|entry| entry.name.as_str())
        .chain(writes.iter().copied())
        .collect();
    validate_overrides(&options.path_types, &path_names, "path")?;
    let locals: BTreeMap<_, _> = blueprint
        .declarations
        .iter()
        .filter(|node| matches!(node.tag.as_str(), "state" | "computed"))
        .filter_map(|node| Some((canonical_name(blueprint, node)?, node.tag == "state")))
        .collect();
    let paths = names(path_names, Some(&options.path_names), "path")?
        .into_iter()
        .map(|name| {
            let path = name.source;
            let (origin, writable) = if let Some(contract) = externs.get(path) {
                (None, !contract.read_only)
            } else if let Some(writable) = locals.get(path) {
                (Some("Local"), *writable)
            } else if path.starts_with('$') || path == "ui.input.device" {
                let global = path == "ui.input.device"
                    || ["$env.", "$locale.", "$asset::"]
                        .iter()
                        .any(|p| path.starts_with(p));
                ((!global).then_some("Token"), false)
            } else {
                (None, writes.contains(path))
            };
            let ty = match options.path_types.get(path) {
                Some(ty) => {
                    let parsed =
                        syn::parse_str::<syn::Type>(ty).map_err(|source| Error::InvalidType {
                            path: path.to_owned(),
                            ty: ty.clone(),
                            source,
                        })?;
                    Some(Cow::Owned(parsed.to_token_stream().to_string()))
                }
                None => externs
                    .get(path)
                    .and_then(|contract| contract.ty)
                    .map(Cow::Borrowed),
            };
            Ok(PathHandle {
                name,
                ty,
                origin,
                writable,
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;

    let actions = actions(names(
        manifest
            .actions
            .iter()
            .map(|entry| entry.name.as_str())
            .collect(),
        Some(&options.action_names),
        "action",
    )?)?;
    let reachable: BTreeSet<_> = manifest
        .templates
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    let mut templates = BTreeSet::new();
    let mut slots = BTreeSet::new();
    for node in blueprint.declarations("template") {
        if let Some(name) = canonical_name(blueprint, node)
            && reachable.contains(name.as_ref())
        {
            templates.insert(name);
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
            )?,
        ),
        (
            "Themes",
            names(themes.iter().map(Cow::as_ref).collect(), None, "theme")?,
        ),
        ("Slots", names(slots, None, "slot")?),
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

struct Name<'a> {
    source: &'a str,
    ident: String,
    constant: String,
}

struct PathHandle<'a> {
    name: Name<'a>,
    ty: Option<Cow<'static, str>>,
    origin: Option<&'static str>,
    writable: bool,
}

struct ActionHandle<'a> {
    name: Name<'a>,
    variant: String,
}

fn actions(names: Vec<Name<'_>>) -> Result<Vec<ActionHandle<'_>>, Error> {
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
            unique(&mut used, "action variant", name.source, &variant)?;
            Ok(ActionHandle { name, variant })
        })
        .collect()
}

fn names<'a>(
    names: BTreeSet<&'a str>,
    overrides: Option<&BTreeMap<String, String>>,
    kind: &'static str,
) -> Result<Vec<Name<'a>>, Error> {
    if let Some(overrides) = overrides {
        validate_overrides(overrides, &names, kind)?;
    }
    let mut used = BTreeMap::new();
    names
        .into_iter()
        .map(|source| {
            let ident = match overrides.and_then(|map| map.get(source)) {
                Some(ident) if is_identifier(ident) => ident.clone(),
                Some(ident) => {
                    return Err(Error::InvalidIdentifier {
                        kind,
                        name: source.to_owned(),
                        identifier: ident.clone(),
                    });
                }
                None if kind == "path" && source.starts_with('$') => {
                    default_identifier(&format!("token {source}"))
                }
                None => default_identifier(source),
            };
            unique(&mut used, kind, source, &ident)?;
            let constant = ident.to_ascii_uppercase();
            Ok(Name {
                source,
                ident,
                constant,
            })
        })
        .collect()
}

fn unique<'a>(
    used: &mut BTreeMap<String, &'a str>,
    kind: &'static str,
    name: &'a str,
    ident: &str,
) -> Result<(), Error> {
    if let Some(first) = used.insert(ident.to_owned(), name) {
        return Err(Error::NameCollision {
            kind,
            first: first.to_owned(),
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

fn default_identifier(name: &str) -> String {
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
    if !is_identifier(&ident) {
        return format!("{ident}_");
    }
    ident
}

fn is_identifier(ident: &str) -> bool {
    ident != "gen"
        && ident.bytes().any(|byte| byte.is_ascii_alphanumeric())
        && ident
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'_')
        && syn::parse_str::<syn::Ident>(ident).is_ok()
}
