//! Byte-wise ABI v1 encoding. All offsets, ids, and counts are checked before publication.
#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

mod admission;
mod catalog;
mod container;
pub(crate) mod dag;
pub(crate) mod host_bus;
mod pools;
mod rom;

use std::collections::BTreeMap;

use fret_loader::*;

use crate::{
    AbiSnapshot, CompileOptions, DOMAIN_PKGID, HostTypes, PackageManifest, blake3_64,
    blake3_128_domain,
    linker::LinkedProgram,
    typecheck::{Checked, types::EncodedTypes},
};
use container::Section;
use dag::{Constant, EncodedDags};

const CAPACITY: LoadError = LoadError::QuotaExceededFailClosed;
const INVALID: LoadError = LoadError::InvalidHeaderOrDigest;

#[derive(Debug)]
pub(crate) struct Artifacts {
    pub(crate) fretb: Vec<u8>,
    pub(crate) fretpak: Option<Vec<u8>>,
    pub(crate) snapshot: Option<AbiSnapshot>,
    pub(crate) mod_near_quota: Vec<&'static str>,
    pub(crate) host_types: HostTypes,
    pub(crate) node_sources: Vec<crate::NodeSource>,
    pub(crate) row_templates: Vec<crate::RowTemplateEntry>,
    pub(crate) internal_row_entries: Vec<String>,
    pub(crate) icon_assets: Vec<([u8; 16], Vec<u8>)>,
}

#[derive(Default)]
struct Strings {
    ids: BTreeMap<String, u32>,
    values: Vec<String>,
}

impl Strings {
    fn id(&mut self, value: &str) -> Result<u32, LoadError> {
        if let Some(id) = self.ids.get(value) {
            return Ok(*id);
        }
        let id = count(self.values.len())?;
        self.values.push(value.to_owned());
        self.ids.insert(value.to_owned(), id);
        Ok(id)
    }

    fn encode_id(&mut self, value: &str, bytes: &mut Vec<u8>) -> Result<(), LoadError> {
        bytes.extend_from_slice(&self.id(value)?.to_le_bytes());
        Ok(())
    }
}

fn count(value: usize) -> Result<u32, LoadError> {
    u32::try_from(value).map_err(|_| CAPACITY)
}

pub(crate) fn encode(
    program: &LinkedProgram,
    checked: Checked,
    manifest: &PackageManifest,
    opts: &CompileOptions,
) -> Result<Artifacts, LoadError> {
    let role = manifest.role.bundle_role().ok_or(INVALID)?;
    let CompileOptions {
        mount_profile: profile,
        pack_mod,
    } = opts;
    let types = checked.types.encode(role)?;
    let dags = dag::encode(&checked.dags, &types, role, profile.allow_mod_hdr_headroom)?;
    let mut strings = Strings::default();
    let mut admission = checked.admission;
    admission.pkg_semver = manifest.version;
    let mut pools = pools::Pools::default();
    let mut sections = Vec::new();
    sections.push(encode_types(program, &types, &checked, &mut strings)?);
    sections.push(pools::resources(&checked.resources, &mut strings)?);
    sections.push(pools::tokens(
        program,
        &checked,
        &mut strings,
        &mut pools,
        role,
        profile,
    )?);
    let pool_refs = pools.gather_bindings(program, &checked, role, profile, &mut admission)?;
    for section in pools.finish()? {
        sections.push(section);
    }
    sections.push(rom::static_styles(
        program,
        &checked,
        &types,
        &mut strings,
        role,
        &mut admission,
        &pool_refs,
    )?);
    let (binding_hash, host_semver) = if role == BundleRole::App {
        let (host_bus, hash) = host_bus::encode(&checked.bus)?;
        sections.push(host_bus);
        sections.push(rom::templates(&checked, &types, &mut strings, &pool_refs)?);
        if !checked.resources.messages.is_empty() {
            sections.push(catalog::encode(&checked.resources.messages, &mut strings)?);
        }
        (hash, None)
    } else {
        let target = manifest
            .mod_target
            .as_ref()
            .ok_or(LoadError::BindingOrVersionMismatch)?;
        sections.push(rom::overrides(
            program,
            &checked,
            &types,
            &mut strings,
            &mut admission,
            &pool_refs,
        )?);
        admission.has_target_range = true;
        admission.target_min_semver = target.target_version.min;
        admission.target_max_excl_semver = target.target_version.max_excl;
        let host_version = program
            .packages
            .get(program.root)
            .and_then(|p| p.target)
            .and_then(|i| program.packages.get(i))
            .map_or(admission.target_min_semver, |p| p.manifest.version);
        (
            blake3_128_domain(DOMAIN_PKGID, target.target.as_bytes(), &[]),
            Some(host_version),
        )
    };
    sections.push(container::admission(&admission));
    sections.push(encode_strings(strings, &checked, &dags)?);
    if !dags.bytes.is_empty() {
        sections.push(Section {
            kind: SectionKind::FlatExprDag,
            count: count(checked.dags.len())?,
            bytes: dags.bytes,
        });
    }
    let uses_hdr = checked.dags.iter().any(|dag| uses_hdr(&dag.root))
        || checked
            .tokens
            .definitions
            .values()
            .flat_map(|schema| schema.fields.values())
            .filter_map(|slot| slot.value.as_ref())
            .any(uses_hdr)
        || checked
            .tokens
            .themes
            .iter()
            .flat_map(|theme| theme.values.values())
            .any(uses_hdr);
    let (fretb, presentation_hash) =
        container::bundle(role, binding_hash, sections, uses_hdr, host_semver, profile)?;
    let host_types = if role == BundleRole::App {
        checked
            .types
            .host_types(&types, &checked.bus.action_types)?
    } else {
        HostTypes::default()
    };
    let node_sources = if role == BundleRole::App {
        rom::node_sources(program, &checked)?
    } else {
        Vec::new()
    };
    let row_templates = if role == BundleRole::App {
        checked
            .structure
            .row_templates
            .iter()
            .filter_map(|(module, reference, rom_entry)| {
                let path = program.modules.get(*module)?.path.clone();
                Some(crate::RowTemplateEntry {
                    path,
                    reference: reference.clone(),
                    rom_entry: rom_entry.clone(),
                })
            })
            .collect()
    } else {
        Vec::new()
    };
    let host_slots = if role == BundleRole::App {
        crate::typecheck::structure::host_slot_contracts(program, &checked)
    } else {
        BTreeMap::new()
    };
    let internal_row_entries = if role == BundleRole::App {
        checked.structure.internal_row_entries.into_iter().collect()
    } else {
        Vec::new()
    };
    let snapshot = (role == BundleRole::App).then_some(AbiSnapshot {
        host_schema_hash: binding_hash,
        presentation_hash,
        export_parts: checked.structure.export_parts,
        exported_tokens: checked.tokens.exported,
        host_slots,
    });
    let icon_assets: Vec<_> = checked
        .resources
        .assets
        .iter()
        .filter(|asset| asset.kind == 1)
        .map(|asset| (asset.digest, asset.bytes.clone()))
        .collect();
    let fretpak = if role == BundleRole::Mod && *pack_mod {
        Some(container::archive(
            &fretb,
            checked
                .resources
                .assets
                .into_iter()
                .map(|asset| (asset.kind, asset.bytes)),
            profile,
        )?)
    } else {
        None
    };
    let mod_near_quota = if role == BundleRole::Mod {
        near_mod_quotas(
            &admission,
            fretb.len(),
            fretpak.as_ref().map_or(0, Vec::len),
        )
    } else {
        Vec::new()
    };
    Ok(Artifacts {
        fretb,
        fretpak,
        snapshot,
        mod_near_quota,
        host_types,
        node_sources,
        row_templates,
        internal_row_entries,
        icon_assets,
    })
}

fn near_mod_quotas(
    admission: &StaticAdmissionSummary,
    bundle_bytes: usize,
    archive_bytes: usize,
) -> Vec<&'static str> {
    let profile = MountProfile::default();
    [
        (
            "bundle bytes",
            bundle_bytes as f64,
            f64::from(profile.max_mod_bundle_bytes),
        ),
        (
            "archive bytes",
            archive_bytes as f64,
            profile.max_mod_pak_bytes as f64,
        ),
        (
            "offscreen layers",
            f64::from(admission.offscreen_layers),
            f64::from(profile.max_mod_offscreen_layers),
        ),
        (
            "blur radius",
            f64::from(admission.max_blur_radius_dp),
            f64::from(profile.max_mod_blur_radius_dp),
        ),
        (
            "dynamic ink slots",
            f64::from(admission.dynamic_ink_slots),
            f64::from(profile.max_mod_dynamic_ink_slots),
        ),
        (
            "dynamic gradient slots",
            f64::from(admission.dynamic_gradient_slots),
            f64::from(profile.max_mod_dynamic_gradient_slots),
        ),
        (
            "dynamic clamp/calc slots",
            f64::from(admission.dynamic_clamp_calc_slots),
            f64::from(profile.max_mod_dynamic_clamp_calc_slots),
        ),
        (
            "concurrent motion tracks",
            f64::from(admission.concurrent_anim_tracks),
            f64::from(profile.max_mod_total_anim_tracks),
        ),
        (
            "font atlas bytes",
            f64::from(admission.font_atlas_bytes),
            f64::from(profile.max_mod_font_atlas_bytes),
        ),
        (
            "texture atlas bytes",
            f64::from(admission.texture_atlas_bytes),
            f64::from(profile.max_mod_texture_atlas_bytes),
        ),
    ]
    .into_iter()
    .filter_map(|(name, used, limit)| (used * 5.0 > limit * 4.0).then_some(name))
    .collect()
}

fn uses_hdr(expr: &dag::Expr) -> bool {
    use dag::ExprKind::*;
    expr.preorder().any(|expr| match &expr.kind {
        Constant(dag::Constant::Color(bits)) => {
            bits.iter().take(3).any(|&b| f32::from_bits(b) > 1.0)
        }
        Load {
            opcode: OP_LOAD_TOKEN,
            a: 1,
            b: 0 | 1,
        } => true,
        _ => false,
    })
}

fn encode_types(
    program: &LinkedProgram,
    types: &EncodedTypes,
    checked: &Checked,
    strings: &mut Strings,
) -> Result<Section, LoadError> {
    let tokens = &checked.tokens;
    let mut enum_symbols = BTreeMap::new();
    for slot in &tokens.imports {
        if slot.abi.slot_type_tag == SLOT_TYPE_TAG_DISCRETE_ENUM {
            let ty = types.id(slot.ty).ok_or(INVALID)?;
            if let std::collections::btree_map::Entry::Vacant(entry) = enum_symbols.entry(ty) {
                let nominal = checked.types.get(slot.ty).ok_or(INVALID)?;
                let mut symbol = nominal.name.clone();
                for (name, _) in &nominal.members {
                    symbol.push('\0');
                    symbol.push_str(name);
                }
                entry.insert(strings.id(&symbol)?.checked_add(1).ok_or(CAPACITY)?);
            }
        }
    }
    let mut bytes = Vec::new();
    let defined_count = tokens
        .definitions
        .values()
        .filter(|schema| schema.id.is_some())
        .count();
    let nominal = count(types.headers.len())?;
    for field in [
        nominal,
        count(types.children.len())?,
        count(defined_count)?,
        count(tokens.imports.len())?,
    ] {
        bytes.extend_from_slice(&field.to_le_bytes());
    }
    let mut units = vec![0u8; types.children.len().div_ceil(8)];
    for (index, (header, variants)) in types.headers.iter().zip(&types.units).enumerate() {
        let ty = FIRST_NOMINAL_TYPE_ID + u16::try_from(index).map_err(|_| CAPACITY)?;
        let [a, b, c, d] = enum_symbols
            .get(&ty)
            .copied()
            .unwrap_or_default()
            .to_le_bytes();
        bytes.extend_from_slice(&[header.kind as u8, header.declared_taint, a, b]);
        bytes.extend_from_slice(&header.child_offset.to_le_bytes());
        bytes.extend_from_slice(&header.child_count.to_le_bytes());
        bytes.extend_from_slice(&[c, d]);
        for &variant in variants {
            let offset = (header.child_offset as usize)
                .checked_add(usize::from(variant))
                .ok_or(INVALID)?;
            *units.get_mut(offset / 8).ok_or(INVALID)? |= 1 << (offset % 8);
        }
    }
    for id in &types.children {
        bytes.extend_from_slice(&id.to_le_bytes());
    }
    bytes.extend_from_slice(&units);
    let mut definitions: Vec<_> = tokens
        .definitions
        .values()
        .filter_map(|s| Some((s.id?, s)))
        .collect();
    definitions.sort_unstable_by_key(|(id, _)| *id);
    for (id, schema) in definitions {
        let m = program.modules.get(schema.module).ok_or(INVALID)?;
        let p = program.packages.get(m.package).ok_or(INVALID)?;
        let package_hash = blake3_128_domain(DOMAIN_PKGID, p.manifest.name.as_bytes(), &[]);
        bytes.extend_from_slice(&package_hash);
        bytes.extend_from_slice(&blake3_64(schema.name.as_bytes()).to_le_bytes());
        bytes.extend_from_slice(&id.to_le_bytes());
        bytes.extend_from_slice(&u16::from(schema.exported).to_le_bytes());
        bytes.extend_from_slice(&count(schema.fields.len())?.to_le_bytes());
        for (path, slot) in &schema.fields {
            bytes.extend_from_slice(&strings.id(path)?.to_le_bytes());
            bytes.extend_from_slice(&slot.id.to_le_bytes());
            bytes.push(slot.abi.slot_type_tag);
            bytes.push(0);
            bytes.extend_from_slice(&slot.abi.type_abi_hash.to_le_bytes());
        }
    }
    for (index, slot) in tokens.imports.iter().enumerate() {
        let record_start = bytes.len();
        let ty = types.id(slot.ty).ok_or(INVALID)?;
        bytes.extend_from_slice(&blake3_64(slot.path.as_bytes()).to_le_bytes());
        bytes.extend_from_slice(&slot.abi.type_abi_hash.to_le_bytes());
        bytes.extend_from_slice(&u16::try_from(index).map_err(|_| CAPACITY)?.to_le_bytes());
        bytes.extend_from_slice(&[slot.abi.slot_type_tag, 0]);
        bytes.extend_from_slice(&ty.to_le_bytes());
        bytes.extend_from_slice(&[0; 2]);
        let desc = ImportedTokenSlotDesc::decode_24b(bytes.get(record_start..).ok_or(INVALID)?)?;
        verify_imported_token_slot(
            desc,
            slot.abi.slot_type_tag,
            slot.abi.type_abi_hash,
            |local| {
                let nominal = checked.types.get(slot.ty)?;
                if local != ty || types.kind(local) != Some(NominalTypeKind::Enum) {
                    return None;
                }
                discrete_enum_abi_hash(
                    &nominal.name,
                    nominal.members.iter().map(|(name, _)| name.as_str()),
                )
            },
        )?;
    }
    Ok(Section {
        kind: SectionKind::TypeAndSchemaTable,
        count: nominal,
        bytes,
    })
}

fn encode_strings(
    mut pool: Strings,
    checked: &Checked,
    dags: &EncodedDags,
) -> Result<Section, LoadError> {
    let locales = checked
        .resources
        .locales
        .iter()
        .map(|s| pool.id(s))
        .collect::<Result<Vec<_>, _>>()?;
    let mut constants = Vec::new();
    for constant in &dags.constants {
        constants.extend_from_slice(&constant.ty.to_le_bytes());
        match &constant.value {
            Constant::Bits(bits) => {
                constants.extend_from_slice(&[0; 6]);
                constants.extend_from_slice(&bits.to_le_bytes());
                constants.extend_from_slice(&[0; 8]);
            }
            Constant::String(value) => {
                constants.extend_from_slice(&[1, 0, 0, 0, 0, 0]);
                constants.extend_from_slice(&pool.id(value)?.to_le_bytes());
                constants.extend_from_slice(&[0; 12]);
            }
            Constant::Color(rgba) => {
                constants.extend_from_slice(&[2, 0, 0, 0, 0, 0]);
                for lane in rgba {
                    constants.extend_from_slice(&lane.to_le_bytes());
                }
            }
        }
    }
    let mut index = Vec::new();
    let mut text = Vec::new();
    for value in &pool.values {
        index.extend_from_slice(&count(text.len())?.to_le_bytes());
        index.extend_from_slice(&count(value.len())?.to_le_bytes());
        text.extend_from_slice(value.as_bytes());
    }
    let mut sources = Vec::new();
    let mut directory = Vec::new();
    for source in &dags.sources {
        directory.extend_from_slice(&count(sources.len() / 8)?.to_le_bytes());
        directory.extend_from_slice(&count(source.len())?.to_le_bytes());
        for source in source {
            sources.extend_from_slice(&[source.opcode, 0]);
            sources.extend_from_slice(&source.a.to_le_bytes());
            sources.extend_from_slice(&source.b.to_le_bytes());
            sources.extend_from_slice(&source.ty.to_le_bytes());
        }
    }
    let strings = count(pool.values.len())?;
    let mut bytes = Vec::new();
    for field in [
        strings,
        count(text.len())?,
        count(locales.len())?,
        count(dags.constants.len())?,
        count(dags.sources.len())?,
        count(sources.len() / 8)?,
        0,
        0,
    ] {
        bytes.extend_from_slice(&field.to_le_bytes());
    }
    bytes.extend(index);
    bytes.extend(text);
    for locale in locales {
        bytes.extend_from_slice(&locale.to_le_bytes());
    }
    bytes.extend(constants);
    bytes.extend(directory);
    bytes.extend(sources);
    Ok(Section {
        kind: SectionKind::StringAndSymPool,
        count: strings,
        bytes,
    })
}
