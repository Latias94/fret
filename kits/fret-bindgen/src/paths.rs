use std::{
    borrow::Cow,
    collections::{BTreeMap, BTreeSet},
};

use fret_data::{
    BlueprintNode, PropExpr, SourceSpan, SurfaceEnvironment, UiBlueprint, UiValue,
    blueprint::BlueprintManifest,
    expr::VectorChannel,
    schema::{Type, TypeGraph, TypeId},
};
use quote::ToTokens;

use crate::{
    Attributes, Error, Name, Options, canonical_name, declarations_by_name, name,
    push_constants::Block,
    symbol_index::Origin,
    types::{Codec, Codecs, scalar_rust},
    validate_overrides,
};

pub(super) enum PathType {
    Stored(Cow<'static, str>),
    Schema(Codec),
}

impl PathType {
    pub fn signature(&self) -> &str {
        match self {
            Self::Stored(ty) => ty,
            Self::Schema(codec) => &codec.signature,
        }
    }

    pub fn rust(&self) -> &str {
        match self {
            Self::Stored(ty) => ty,
            Self::Schema(codec) => &codec.rust,
        }
    }
}

pub(super) struct Handles {
    pub paths: Vec<PathHandle>,
    pub locals: Vec<LocalHandle>,
}

pub(super) struct PathHandle {
    pub name: Name,
    pub base: String,
    pub channel: Option<VectorChannel>,
    pub ty: Option<PathType>,
    pub scope: PathScope,
    pub writable: bool,
    pub wire_codec: Option<String>,
    pub push_constants: Option<Block>,
}

#[derive(Debug)]
pub(super) enum PathScope {
    Global,
    MountLocal,
    Environment,
    Token { fallback: Option<String> },
}

impl PathScope {
    pub fn is_scoped_token(&self) -> bool {
        matches!(self, Self::Environment | Self::Token { .. })
    }
}

pub(super) struct LocalHandle {
    pub name: Name,
    pub owner: String,
    pub state: String,
    pub writable: bool,
    pub channel: Option<VectorChannel>,
    pub ty: Option<PathType>,
}

impl Handles {
    pub fn collect(
        blueprint: &UiBlueprint,
        manifest: &BlueprintManifest,
        graph: &TypeGraph,
        codecs: &mut Codecs<'_>,
        options: &Options,
    ) -> Result<Self, Error> {
        let named_locals: BTreeMap<_, _> = blueprint
            .declarations
            .iter()
            .filter(|node| matches!(node.tag.as_str(), "state" | "computed"))
            .filter_map(|node| Some((canonical_name(blueprint, node)?, node)))
            .collect();
        let externs = declarations_by_name(blueprint, "extern");
        let mut paths = BTreeMap::<_, (bool, Option<String>)>::new();
        let mut local_accesses = BTreeSet::new();
        for (entry, write) in manifest
            .read_paths
            .iter()
            .map(|entry| (entry, false))
            .chain(manifest.write_paths.iter().map(|entry| (entry, true)))
        {
            let channel = entry.channel.map(VectorChannel::index);
            if let Some(declaration) = entry.local_declaration {
                local_accesses.insert((span_key(declaration), channel));
            } else {
                let base = entry.name.as_str();
                let (writable, fallback) = paths.entry((base, channel)).or_default();
                *writable |= write;
                let namespace = blueprint.namespace(entry.span.file_id);
                if fallback.is_none()
                    && !namespace.is_empty()
                    && let Some(authored) = base
                        .strip_prefix('$')
                        .and_then(|name| name.strip_prefix(namespace)?.strip_prefix("::"))
                {
                    *fallback = Some(format!("${authored}"));
                }
            }
        }

        let mut possible = BTreeSet::new();
        let mut global_names = BTreeMap::new();
        let globals = paths
            .iter()
            .map(|(&(base, index), (write, fallback))| {
                let write = *write;
                let channel = index.and_then(VectorChannel::from_index);
                let (source, key, alternate, hint) = access_names(base, channel, |candidate| {
                    paths.contains_key(&(candidate, None))
                });
                let mut name = name(
                    &source,
                    &hint,
                    path_override(&options.path_names, &key, alternate.as_deref())?,
                    "path",
                    options.edition,
                    &mut global_names,
                )?;
                let contract_nodes = externs.get(base);
                let external = contract_nodes.and_then(|nodes| nodes.last()).copied();
                if let Some(node) = external {
                    name.attributes = Attributes::new(blueprint, node);
                }
                let local = named_locals.get(base).copied();
                name.origins.extend(
                    contract_nodes
                        .into_iter()
                        .flatten()
                        .copied()
                        .chain(local.filter(|_| external.is_none()))
                        .filter_map(Origin::new),
                );
                let (scope, writable) = if let Some(contract) = external {
                    let read_only = contract.prop("read-only").is_some_and(|entry| {
                        matches!(entry.value, PropExpr::Literal(UiValue::Bool(true)))
                    });
                    (
                        PathScope::Global,
                        !read_only && (channel.is_none() || write),
                    )
                } else if let Some(local) = local {
                    (
                        PathScope::MountLocal,
                        local.tag == "state" && (channel.is_none() || write),
                    )
                } else if SurfaceEnvironment::supports_token(base) {
                    (PathScope::Environment, false)
                } else if base.starts_with('$')
                    && !["$env.", "$locale.", "$asset::"]
                        .iter()
                        .any(|prefix| base.starts_with(prefix))
                {
                    (
                        PathScope::Token {
                            fallback: fallback.clone(),
                        },
                        false,
                    )
                } else {
                    (PathScope::Global, write)
                };
                let ty = path_type(
                    options,
                    &key,
                    alternate.as_deref(),
                    channel.is_some(),
                    external
                        .or(local)
                        .and_then(|node| graph.declaration_type(node.span)),
                    codecs,
                )?;
                possible.insert(key);
                possible.extend(alternate);
                Ok(PathHandle {
                    name,
                    base: base.to_owned(),
                    channel,
                    ty,
                    scope,
                    writable,
                    wire_codec: external
                        .and_then(|node| node.prop("@codec")?.as_str())
                        .map(str::to_owned),
                    push_constants: external
                        .filter(|_| channel.is_none())
                        .and_then(|node| Block::for_extern(node, graph, options.edition)),
                })
            })
            .collect::<Result<_, Error>>()?;

        let reachable: BTreeSet<_> = manifest
            .templates
            .iter()
            .map(|entry| span_key(entry.span))
            .collect();
        let declarations: BTreeMap<_, _> = blueprint
            .declarations("template")
            .filter(|node| reachable.contains(&span_key(node.span)))
            .filter_map(|node| Some((blueprint.template_owner(node)?, node)))
            .flat_map(|(template, node)| {
                node.children
                    .iter()
                    .filter(|node| matches!(node.tag.as_str(), "state" | "computed"))
                    .map(move |state| (span_key(state.span), (template.clone(), state)))
            })
            .collect();
        local_accesses.extend(
            declarations
                .iter()
                .filter(|(_, (_, node))| node.tag == "state")
                .map(|(&key, _)| (key, None)),
        );
        let mut owners = BTreeMap::<_, BTreeSet<_>>::new();
        for &(key, _) in &local_accesses {
            let (_, state) = &declarations[&key];
            owners.entry(state_name(state)).or_default().insert(key);
        }
        let mut local_names = BTreeMap::new();
        let locals = local_accesses
            .into_iter()
            .map(|(decl, index)| {
                let (owner, state) = &declarations[&decl];
                let base = state_name(state);
                let channel = index.and_then(VectorChannel::from_index);
                let mut key = format!("local:{owner}::{base}");
                let mut hint = if owners[base].len() > 1 {
                    format!("{owner}.{base}")
                } else {
                    base.to_owned()
                };
                if let Some(channel) = channel {
                    key.push_str(&format!("[{}]", channel.index()));
                    hint.push('.');
                    hint.push_str(axis(channel));
                }
                let mut name = name(
                    &key,
                    &hint,
                    options.path_names.get(&key),
                    "local state",
                    options.edition,
                    &mut local_names,
                )?;
                name.origins.extend(Origin::new(state));
                let ty = path_type(
                    options,
                    &key,
                    None,
                    channel.is_some(),
                    graph.declaration_type(state.span),
                    codecs,
                )?;
                possible.insert(key);
                Ok(LocalHandle {
                    name,
                    owner: owner.to_string(),
                    state: base.to_owned(),
                    writable: state.tag == "state",
                    channel,
                    ty,
                })
            })
            .collect::<Result<_, Error>>()?;

        let used = possible.iter().map(String::as_str).collect();
        validate_overrides(&options.path_types, &used, "path")?;
        validate_overrides(&options.path_names, &used, "path")?;
        Ok(Self {
            paths: globals,
            locals,
        })
    }
}

pub(super) fn span_key(span: SourceSpan) -> (u32, usize, usize) {
    (span.file_id, span.start, span.len)
}

fn state_name(state: &BlueprintNode) -> &str {
    state
        .arg(0)
        .and_then(|entry| entry.as_str())
        .expect("compiled instance state name")
}

pub(super) fn axis(channel: VectorChannel) -> &'static str {
    match channel {
        VectorChannel::X => "X",
        VectorChannel::Y => "Y",
        VectorChannel::Z => "Z",
        VectorChannel::W => "W",
    }
}

fn access_names(
    base: &str,
    channel: Option<VectorChannel>,
    has_flat: impl Fn(&str) -> bool,
) -> (String, String, Option<String>, String) {
    let Some(channel) = channel else {
        return (base.to_owned(), global_key(base), None, base.to_owned());
    };
    let dot = format!("{base}.{}", axis(channel).to_ascii_lowercase());
    let indexed = format!("{base}[{}]", channel.index());
    let component_key = if has_flat(&indexed) {
        format!("channel:{indexed}")
    } else {
        global_key(&indexed)
    };
    if has_flat(&dot) {
        let hint = format!("{dot}_channel");
        (indexed, component_key, None, hint)
    } else {
        let key = global_key(&dot);
        (dot.clone(), key, Some(component_key), dot)
    }
}

fn global_key(name: &str) -> String {
    if ["local:", "global:", "channel:"]
        .iter()
        .any(|prefix| name.starts_with(prefix))
    {
        format!("global:{name}")
    } else {
        name.to_owned()
    }
}

fn path_override<'a>(
    overrides: &'a BTreeMap<String, String>,
    key: &str,
    alt: Option<&str>,
) -> Result<Option<&'a String>, Error> {
    let primary = overrides.get(key);
    let alternate = alt.and_then(|alt| overrides.get(alt));
    if primary.is_some() && alternate.is_some() {
        return Err(Error::DuplicateOverride {
            path: key.to_owned(),
        });
    }
    Ok(primary.or(alternate))
}

fn path_type(
    options: &Options,
    key: &str,
    alt: Option<&str>,
    channel: bool,
    declared: Option<TypeId>,
    codecs: &mut Codecs<'_>,
) -> Result<Option<PathType>, Error> {
    if let Some(ty) = path_override(&options.path_types, key, alt)? {
        let parsed = syn::parse_str::<syn::Type>(ty).map_err(|source| Error::InvalidType {
            path: key.to_owned(),
            ty: ty.clone(),
            source,
        })?;
        if channel && !is_channel_type(&parsed) {
            return Err(Error::InvalidChannelType {
                path: key.to_owned(),
                ty: ty.clone(),
            });
        }
        return Ok(Some(PathType::Stored(Cow::Owned(
            parsed.to_token_stream().to_string(),
        ))));
    }
    if channel {
        return Ok(Some(PathType::Stored(Cow::Borrowed(
            "::core::primitive::f32",
        ))));
    }
    let Some(id) = declared else { return Ok(None) };
    let ty = match *codecs.get(id) {
        Type::Scalar(_, kind) => PathType::Stored(Cow::Borrowed(scalar_rust(kind))),
        Type::Value => return Ok(None),
        Type::List(inner) | Type::Map(inner) if matches!(codecs.get(inner), Type::Value) => {
            return Ok(None);
        }
        _ => PathType::Schema(codecs.codec(id)?),
    };
    Ok(Some(ty))
}

fn is_channel_type(ty: &syn::Type) -> bool {
    let syn::Type::Path(ty) = ty else {
        return false;
    };
    if ty.qself.is_some()
        || ty
            .path
            .segments
            .iter()
            .any(|segment| !segment.arguments.is_empty())
    {
        return false;
    }
    let names: Vec<_> = ty
        .path
        .segments
        .iter()
        .map(|segment| segment.ident.to_string())
        .collect();
    match names.as_slice() {
        [scalar] => ty.path.leading_colon.is_none() && matches!(scalar.as_str(), "f32" | "f64"),
        [module, primitive, scalar] => {
            matches!(module.as_str(), "core" | "std")
                && primitive == "primitive"
                && matches!(scalar.as_str(), "f32" | "f64")
        }
        _ => false,
    }
}
