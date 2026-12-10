use std::collections::BTreeMap;

use fret_data::patch::CompiledModule;

use crate::{
    Error, Name, Options, declarations_by_name,
    host_bus::HostBus,
    names,
    push_constants::Block,
    rust_type,
    types::{Codec, Codecs, scalar_rust},
};

pub(super) enum PathType {
    Stored(String),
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

pub(super) struct PathHandle {
    pub name: Name,
    pub ty: PathType,
    pub writable: bool,
    pub push_constants: Option<Block>,
}

pub(super) fn collect(
    compiled: &CompiledModule,
    bus: &HostBus,
    codecs: &mut Codecs<'_>,
    options: &Options,
) -> Result<Vec<PathHandle>, Error> {
    let blueprint = compiled.documents();
    let declarations = declarations_by_name(blueprint, "extern");
    let resolved = compiled.public_bundle_externs()?;
    if resolved.len() != bus.externs.len() {
        return Err(Error::InvalidHostMetadata("extern"));
    }
    let externs: BTreeMap<_, _> = resolved
        .into_iter()
        .zip(&bus.externs)
        .map(|((source, readonly, ty), layout)| {
            if readonly != layout.readonly {
                return Err(Error::InvalidHostMetadata("extern"));
            }
            Ok((source, (layout, ty)))
        })
        .collect::<Result<_, _>>()?;
    let keys = externs.keys().copied().collect();
    crate::validate_overrides(&options.path_types, &keys, "path")?;
    names(keys, Some(&options.path_names), "path", options.edition)?
        .into_iter()
        .map(|mut name| {
            let (layout, id) = externs[name.source.as_str()];
            if let Some(declaration) = declarations.get(name.source.as_str()) {
                name.annotate(blueprint, declaration);
            }
            let ty = if let Some(ty) = options.path_types.get(&name.source) {
                PathType::Stored(rust_type::normalize(ty, options.edition).ok_or_else(|| {
                    Error::InvalidType {
                        path: name.source.clone(),
                        ty: ty.clone(),
                    }
                })?)
            } else if let Some(kind) = codecs.scalar_kind(id) {
                PathType::Stored(scalar_rust(kind).to_owned())
            } else {
                PathType::Schema(codecs.codec(id, &name.ident)?)
            };
            Ok(PathHandle {
                name,
                ty,
                writable: !layout.readonly,
                push_constants: Block::for_extern(compiled, id, layout, codecs, options.edition)?,
            })
        })
        .collect()
}
