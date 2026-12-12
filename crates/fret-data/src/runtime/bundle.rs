//! Owned, cold-verified Fret ABI v1 bundles and Mod archives.

#![deny(
    clippy::expect_used,
    clippy::indexing_slicing,
    clippy::panic,
    clippy::unwrap_used
)]

mod archive;
mod catalog;
mod dag;
mod pools;
mod symbols;
mod types;

#[cfg(all(test, feature = "source"))]
mod tests;

use std::{
    fmt,
    ops::Range,
    sync::{Arc, Weak},
};

use fret_core::runtime::StrRef;
use fret_loader::{
    BundleRole, DOMAIN_HOSTABI, FretbHeader, LoadError, MAX_SECTIONS, MountProfile,
    NominalTypeKind, SafeBytes, SectionEntry, SectionKind, StaticAdmissionSummary,
    VerifiedHostBusBindings, blake3_128_domain, check_mod_admission_and_semver,
    verify_fretb_envelope, verify_host_bus_bindings, verify_static_rgba_slot,
};

pub use archive::ModArchive;
pub use dag::Dag;
pub use pools::AssetDescriptor;
pub use symbols::{Constant, ConstantValue};

const INVALID: LoadError = LoadError::InvalidHeaderOrDigest;
const CAPACITY: LoadError = LoadError::QuotaExceededFailClosed;
const BOUNDS: LoadError = LoadError::ModPolicyOrBoundsViolation;

/// An exact type in a DAG's compiler-emitted source tape.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DagSource {
    /// Opcode that reads this source.
    pub opcode: u8,
    /// First immediate source operand.
    pub a: u16,
    /// Second immediate source operand. `OP_LOAD_I18N` uses zero here.
    pub b: u16,
    /// Exact expected type at the source. The mount resolves scoped sources.
    pub ty: u16,
}

/// Failure while loading or using a Fret bundle.
#[derive(Debug)]
pub enum BundleError {
    /// An ABI v1 binary or admission check failed.
    Load(LoadError),
    /// Source compilation did not produce a loadable bundle.
    #[cfg(feature = "source")]
    Compile(Vec<fret_compiler::CompilerDiagnostic>),
    /// The mount could not admit the verified bundle in its host context.
    Mount {
        /// Diagnostic code for the failed check.
        code: &'static str,
        /// Description of the failed check.
        message: &'static str,
    },
    /// An authored extern disagrees with its host path's value or active contract.
    ExternConflict(smol_str::SmolStr),
    /// A registered host property is missing or its ABI type disagrees with the contract.
    ControlProperty {
        /// Registered control name.
        tag: &'static str,
        /// Property named by the registration.
        property: &'static str,
        /// Whether the declaration omitted the property.
        missing: bool,
        /// Template owner and preorder node record for source diagnostics.
        site: (u16, u32),
    },
    /// A registered control's authored parts do not satisfy its attachment contract.
    ControlPart(crate::schema::ControlAttachError),
    /// The host submitted an invalid or stale virtual adapter snapshot.
    VirtualAdapter(crate::patch::VirtualAdapterError),
    /// A restricted App exceeded a host capability or resource limit.
    Sandbox(crate::sandbox::ValidationIssue),
    /// The runtime could not resolve or apply a bundle record.
    Runtime {
        /// Diagnostic code for the failed operation.
        code: &'static str,
        /// Description of the failed operation.
        message: &'static str,
    },
}

impl BundleError {
    /// Returns the ABI, compiler, mount, or runtime diagnostic code.
    pub fn diagnostic_code(&self) -> &str {
        match self {
            Self::Load(error) => error.diagnostic_code(),
            #[cfg(feature = "source")]
            Self::Compile(diagnostics) => diagnostics
                .iter()
                .find(|diag| diag.severity == fret_compiler::Severity::Error)
                .map_or("E507", |diag| diag.code.as_str()),
            Self::Mount { code, .. } | Self::Runtime { code, .. } => code,
            Self::ControlProperty { .. } | Self::ControlPart(_) => "E205",
            Self::VirtualAdapter(_) => "E307",
            Self::ExternConflict(_) | Self::Sandbox(_) => "E410",
        }
    }
}

impl From<LoadError> for BundleError {
    fn from(error: LoadError) -> Self {
        Self::Load(error)
    }
}

impl fmt::Display for BundleError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Load(error) => error.fmt(f),
            #[cfg(feature = "source")]
            Self::Compile(diagnostics) => match diagnostics
                .iter()
                .find(|diag| diag.severity == fret_compiler::Severity::Error)
            {
                Some(error) => error.fmt(f),
                None => write!(
                    f,
                    "{}: package has no runtime bundle",
                    self.diagnostic_code()
                ),
            },
            Self::Mount { code, message } | Self::Runtime { code, message } => {
                write!(f, "{code}: {message}")
            }
            Self::ExternConflict(path) => write!(
                f,
                "E410: extern conflicts with the host value or an active contract at `{path}`"
            ),
            Self::ControlProperty {
                tag,
                property,
                missing: true,
                ..
            } => {
                write!(f, "E205: `{tag}` requires `{property}`")
            }
            Self::ControlProperty {
                tag,
                property,
                missing: false,
                ..
            } => {
                write!(
                    f,
                    "E205: `{tag}` property `{property}` has an incompatible type"
                )
            }
            Self::ControlPart(error) => error.fmt(f),
            Self::VirtualAdapter(error) => error.fmt(f),
            Self::Sandbox(error) => error.fmt(f),
        }
    }
}

impl std::error::Error for BundleError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::Load(error) => Some(error),
            Self::Sandbox(error) => Some(error),
            _ => None,
        }
    }
}

/// An immutable ABI v1 bundle that shares its verified storage across clones.
///
/// Host identity, scoped bindings, interpreted ROM and schema records, and cumulative
/// admission are checked by the mount against its current host and resource grants.
#[derive(Clone)]
pub struct FretBundle(Arc<OwnedBundle>);

pub(super) struct BundleImage(Weak<OwnedBundle>);

impl BundleImage {
    pub(super) fn matches(&self, bundle: &FretBundle) -> bool {
        std::ptr::eq(self.0.as_ptr(), Arc::as_ptr(&bundle.0))
    }
}

struct OwnedBundle {
    bytes: Vec<u8>,
    bundle: Range<usize>,
    verified: VerifiedBundle,
}

struct VerifiedBundle {
    header: FretbHeader,
    directory: [Option<SectionEntry>; MAX_SECTIONS],
    admission: StaticAdmissionSummary,
    requires_hdr: bool,
    symbols: symbols::SymbolPool,
    types: types::TypeTable,
    dags: dag::DagTable,
    assets: pools::AssetPool,
    calcs: pools::CalcPool,
}

impl fmt::Debug for FretBundle {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("FretBundle")
            .field("header", &self.header())
            .field("admission", &self.admission())
            .finish_non_exhaustive()
    }
}

impl FretBundle {
    pub(super) fn same_image(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    pub(super) fn image_ref(&self) -> BundleImage {
        BundleImage(Arc::downgrade(&self.0))
    }

    pub(super) fn same_expression_layout(&self, other: &Self) -> bool {
        self.0.verified.symbols.same_sources(
            self.symbols(),
            &other.0.verified.symbols,
            other.symbols(),
        )
    }

    pub(super) fn constant_rows(&self) -> Option<&[[u8; 24]]> {
        self.0.verified.symbols.constant_bytes(self.symbols())
    }

    pub(super) fn dag_constants(&self, id: u32) -> Option<&[[u8; 24]]> {
        let rows = self.constant_rows()?;
        let range = self.0.verified.dags.constant_range(
            self.section(SectionKind::FlatExprDag)?,
            id,
            rows.len(),
        )?;
        rows.get(range)
    }

    pub(super) fn string_constants(&self) -> &[u32] {
        self.0.verified.symbols.string_constants()
    }

    pub(super) fn dag_count(&self) -> usize {
        self.0.verified.dags.len()
    }

    pub(super) fn symbol_count(&self) -> u32 {
        self.0.verified.symbols.string_count()
    }

    pub(super) fn same_locales(&self, other: &Self) -> bool {
        let count = self.0.verified.symbols.locale_count();
        count == other.0.verified.symbols.locale_count()
            && (0..count).all(|id| self.locale(id as u16) == other.locale(id as u16))
    }

    pub(super) fn same_symbol_prefix(&self, other: &Self, count: u32) -> bool {
        self.0
            .verified
            .symbols
            .symbol_prefix(self.symbols(), count)
            .is_some_and(|prefix| {
                other
                    .0
                    .verified
                    .symbols
                    .symbol_prefix(other.symbols(), count)
                    == Some(prefix)
            })
    }

    pub(super) fn dag_using_constant(&self, constant: u32) -> Option<u32> {
        self.0
            .verified
            .dags
            .dag_using_constant(self.section(SectionKind::FlatExprDag)?, constant)
    }

    /// Verifies a standalone `.fretb` and takes an owned snapshot of the bytes.
    /// Signature verification fails unless a verifier is supplied when the profile requires it.
    pub fn from_fretb(bytes: &[u8], profile: &MountProfile) -> Result<Self, BundleError> {
        Self::from_fretb_with_signature_verifier(bytes, profile, |_, _| false)
    }

    /// Verifies a standalone bundle against a generated host binding hash.
    /// Rejects an incompatible hash before hashing the body or decoding any pools.
    pub fn from_fretb_with_binding_hash(
        bytes: &[u8],
        profile: &MountProfile,
        binding_hash: [u8; 16],
    ) -> Result<Self, BundleError> {
        let verified = VerifiedBundle::decode(bytes, profile, Some(binding_hash), |_, _| false)?;
        Ok(Self::snapshot(bytes, 0..bytes.len(), verified)?)
    }

    /// Loads a `.fretb` using the host's Ed25519 verifier for the ABI's 80-byte signed message.
    pub fn from_fretb_with_signature_verifier(
        bytes: &[u8],
        profile: &MountProfile,
        verify_ed25519: impl Fn(&[u8; 80], &[u8; 64]) -> bool,
    ) -> Result<Self, BundleError> {
        let verified = VerifiedBundle::decode(bytes, profile, None, verify_ed25519)?;
        Ok(Self::snapshot(bytes, 0..bytes.len(), verified)?)
    }

    fn snapshot(
        bytes: &[u8],
        bundle: Range<usize>,
        verified: VerifiedBundle,
    ) -> Result<Self, LoadError> {
        let mut owned = Vec::new();
        owned.try_reserve_exact(bytes.len()).map_err(|_| CAPACITY)?;
        owned.extend_from_slice(bytes);
        Ok(Self(Arc::new(OwnedBundle {
            bytes: owned,
            bundle,
            verified,
        })))
    }

    /// Returns the verified container header, including the signature verification result.
    pub fn header(&self) -> FretbHeader {
        self.0.verified.header
    }

    /// Returns the bundle's admission declaration for host-context checks.
    pub fn admission(&self) -> StaticAdmissionSummary {
        self.0.verified.admission
    }

    /// Returns the section directory entry for `kind`, if present.
    pub fn section_entry(&self, kind: SectionKind) -> Option<SectionEntry> {
        find_section(&self.0.verified.directory, kind)
    }

    /// Borrows a section from the verified envelope.
    pub fn section(&self, kind: SectionKind) -> Option<&[u8]> {
        self.section_entry(kind)?
            .slice(self.0.bytes.get(self.0.bundle.clone())?)
    }

    /// Recreates the loader's borrowed host bus view for cold App binding.
    pub fn host_bus(&self) -> Option<VerifiedHostBusBindings<'_>> {
        verify_host_bus_bindings(self.section(SectionKind::HostBusBindings)?).ok()
    }

    /// Returns the encoded schema records following the verified nominal type prefix.
    pub fn schema_metadata(&self) -> Option<&[u8]> {
        self.section(SectionKind::TypeAndSchemaTable)?
            .get(self.0.verified.types.schema_offset()..)
    }

    /// Borrows a string by its bundle-local string ID.
    pub fn string(&self, id: u32) -> Option<&str> {
        self.0.verified.symbols.string(self.symbols(), id)
    }

    /// Returns a ROM reference into [`Self::text_bytes`].
    pub fn str_ref(&self, id: u32) -> Option<StrRef> {
        self.0.verified.symbols.str_ref(self.symbols(), id)
    }

    /// Borrows the contiguous UTF-8 backing storage used by ROM string references.
    pub fn text_bytes(&self) -> &[u8] {
        self.0.verified.symbols.text(self.symbols())
    }

    /// Returns a bundle-local locale string. An empty string represents the null locale.
    pub fn locale(&self, id: u16) -> Option<&str> {
        let pool = &self.0.verified.symbols;
        let section = self.symbols();
        pool.string(section, pool.locale_id(section, id)?)
    }

    /// Reads a verified constant by its global index within the bundle.
    pub fn constant(&self, id: u32) -> Option<Constant> {
        self.0.verified.symbols.constant(self.symbols(), id)
    }

    /// Borrows an expression DAG by its bundle-local directory index.
    pub fn dag(&self, id: u32) -> Option<Dag<'_>> {
        self.0.verified.dags.get(
            self.section(SectionKind::FlatExprDag)?,
            &self.0.verified.symbols,
            self.symbols(),
            id,
        )
    }

    /// Returns the nominal type kind, ignoring outer nullability.
    pub fn nominal_kind(&self, ty: u16) -> Option<NominalTypeKind> {
        self.0.verified.types.kind(ty)
    }

    pub(super) fn token_enum_hash(&self, ty: u16) -> Option<u64> {
        self.0.verified.types.token_enum_hash(ty)
    }

    /// Returns the number of declared children, including unit variants on enums.
    /// Lists declare one element type.
    pub fn child_count(&self, ty: u16) -> Option<u16> {
        self.0.verified.types.slot_count(ty)
    }

    /// Returns a field, list element, or payload type. Unit variants have no child type.
    pub fn child_type(&self, ty: u16, slot: u16) -> Option<u16> {
        self.0.verified.types.child(ty, slot)
    }

    /// Resolves the exact type's taint, including outer nullability.
    pub fn taint(&self, ty: u16) -> Option<u8> {
        self.0.verified.types.taint(ty)
    }

    /// Returns the descriptor for the numbered local asset.
    pub fn asset(&self, id: u32) -> Option<AssetDescriptor> {
        self.0
            .verified
            .assets
            .get(self.section(SectionKind::AssetAndFontTable)?, id)
    }

    pub(crate) fn cue_id(&self, id: u32) -> Option<fret_core::input::CueId> {
        let asset = self.asset(id).filter(|asset| asset.kind == 3)?;
        let path = self.string(asset.path_id)?;
        let path = path.strip_prefix("assets/").unwrap_or(path);
        let name = path.rsplit_once('.').map_or(path, |(stem, _)| stem);
        Some(fret_core::input::CueId(name.into()))
    }

    /// Returns the number of bundle-local assets.
    pub fn asset_count(&self) -> u32 {
        self.0.verified.assets.asset_count
    }

    /// Returns the number of bundle-local font families.
    pub fn font_count(&self) -> u32 {
        self.0.verified.assets.font_count
    }

    pub(super) fn font_family(&self, id: u32) -> Option<&str> {
        let assets = self.0.verified.assets;
        if id >= assets.font_count {
            return None;
        }
        let mut bytes = self.section(SectionKind::AssetAndFontTable)?;
        take(&mut bytes, 1 + assets.font_count as usize, 16)?;
        take(&mut bytes, assets.asset_count as usize, 32)?;
        for index in 0..=id {
            let header = SafeBytes(take(&mut bytes, 1, 12)?);
            if index == id {
                return self.string(header.u32_le(0)?);
            }
            take(&mut bytes, header.u32_le(4)? as usize, 4)?;
            take(&mut bytes, header.u32_le(8)? as usize, 4)?;
        }
        None
    }

    /// Returns `(has_percent, has_viewport_unit)` for a verified static calculation.
    pub fn calc_flags(&self, id: u32) -> Option<(bool, bool)> {
        self.0.verified.calcs.flags(id)
    }

    pub(super) fn solid_ink(&self, id: u32) -> Option<[f32; 4]> {
        let mut bytes = self.section(SectionKind::InkAndGradient)?;
        let header = SafeBytes(take(&mut bytes, 1, 16)?);
        let inks = header.u32_le(0)?;
        if id >= inks {
            return None;
        }
        let table = take(&mut bytes, inks as usize, 16)?;
        let offset = usize::try_from(id).ok()?.checked_mul(16)?;
        let row = SafeBytes(table.get(offset..offset + 16)?);
        Some([
            row.f32_le(0)?,
            row.f32_le(4)?,
            row.f32_le(8)?,
            row.f32_le(12)?,
        ])
    }

    pub(super) fn bg_image_template(&self, id: u32) -> Option<fret_loader::BgImageTemplateDesc> {
        let mut bytes = self.section(SectionKind::InkAndGradient)?;
        let header = SafeBytes(take(&mut bytes, 1, 16)?);
        let inks = header.u32_le(0)?;
        let gradients = header.u32_le(4)?;
        let images = header.u32_le(8)?;
        if id >= images {
            return None;
        }
        take(&mut bytes, inks as usize, 16)?;
        take(
            &mut bytes,
            gradients as usize,
            fret_loader::GRADIENT_TEMPLATE_LEN,
        )?;
        let table = take(
            &mut bytes,
            images as usize,
            fret_loader::BG_IMAGE_TEMPLATE_LEN,
        )?;
        let offset = usize::try_from(id)
            .ok()?
            .checked_mul(fret_loader::BG_IMAGE_TEMPLATE_LEN)?;
        let raw = table.get(offset..offset + fret_loader::BG_IMAGE_TEMPLATE_LEN)?;
        fret_loader::BgImageTemplateDesc::decode_verify_and_relocate(
            raw,
            self.asset_count(),
            inks,
            &fret_loader::PoolRelocationBase::default(),
            |schema, slot| Some((schema, slot)),
        )
        .ok()
    }

    fn symbols(&self) -> &[u8] {
        self.section(SectionKind::StringAndSymPool)
            .unwrap_or_default()
    }
}

impl VerifiedBundle {
    fn decode(
        bytes: &[u8],
        profile: &MountProfile,
        expected_binding_hash: Option<[u8; 16]>,
        verify_ed25519: impl Fn(&[u8; 80], &[u8; 64]) -> bool,
    ) -> Result<Self, LoadError> {
        let (header, directory) = verify_fretb_envelope(
            bytes,
            expected_binding_hash,
            profile,
            blake3_128_domain,
            verify_ed25519,
        )?;
        let section = |kind| {
            let entry = find_section(&directory, kind)?;
            Some((entry.slice(bytes)?, entry.elem_count))
        };
        let raw_bus = section(SectionKind::HostBusBindings);
        if let Some((bus, _)) = raw_bus
            && blake3_128_domain(DOMAIN_HOSTABI, &[], bus) != header.binding_hash
        {
            return Err(LoadError::BindingOrVersionMismatch);
        }
        let (raw_admission, count) = section(SectionKind::StaticAdmission).ok_or(INVALID)?;
        if count != 1 {
            return Err(INVALID);
        }
        let admission = StaticAdmissionSummary::decode_48b(raw_admission, header.role)?;
        let check_admission = |minimum: &StaticAdmissionSummary| {
            if header.role == BundleRole::Mod {
                check_mod_admission_and_semver(
                    admission.target_min_semver,
                    &StaticAdmissionSummary::default(),
                    &admission,
                    minimum,
                    profile,
                )?;
            } else if !admission.max_blur_radius_dp.is_finite()
                || admission.max_blur_radius_dp < 0.0
            {
                return Err(BOUNDS);
            }
            Ok(())
        };
        check_admission(&StaticAdmissionSummary::default())?;

        let (raw_symbols, count) = section(SectionKind::StringAndSymPool).ok_or(INVALID)?;
        let symbols = symbols::SymbolPool::decode(raw_symbols, count)?;
        let strings = |id| symbols.string(raw_symbols, id);
        let (assets, minimum) =
            pools::AssetPool::decode(section(SectionKind::AssetAndFontTable), strings)?;
        check_admission(&minimum)?;
        let types = types::TypeTable::decode(
            section(SectionKind::TypeAndSchemaTable),
            header.role,
            strings,
        )?;
        let calcs = pools::CalcPool::decode(section(SectionKind::SizingAndCalcPool), header.role)?;
        let hdr_ink = pools::verify_ink(
            section(SectionKind::InkAndGradient),
            section(SectionKind::AssetAndFontTable).map(|(bytes, _)| bytes),
            assets,
            header.role,
            profile,
        )?;
        pools::verify_metrics(
            section(SectionKind::TextMetricsPool),
            &calcs,
            assets.font_count,
            symbols.locale_count(),
            header.role,
        )?;
        let bus = raw_bus
            .map(|(bytes, count)| verify_bus(bytes, count))
            .transpose()?;
        let catalog =
            catalog::Catalog::decode(section(SectionKind::I18nCatalog), &symbols, raw_symbols)?;
        let raw_assets = section(SectionKind::AssetAndFontTable).map(|(bytes, _)| bytes);
        let hdr_constants = symbols.verify_constants(raw_symbols, header.role, profile, |id| {
            assets.get(raw_assets?, id).map(|asset| asset.kind)
        })?;
        let dags = dag::DagTable::decode(
            section(SectionKind::FlatExprDag),
            dag::Verification {
                symbols: &symbols,
                raw_symbols,
                types: &types,
                bus,
                catalog,
                role: header.role,
                allow_mod_hdr: profile.allow_mod_hdr_headroom,
            },
        )?;
        let requires_hdr = header.uses_hdr_color || hdr_ink || hdr_constants || dags.reads_hdr_env;
        Ok(Self {
            header,
            directory,
            admission,
            requires_hdr,
            symbols,
            types,
            dags,
            assets,
            calcs,
        })
    }
}

fn verify_rgba(
    rgba: [f32; 4],
    role: BundleRole,
    profile: &MountProfile,
) -> Result<bool, LoadError> {
    verify_static_rgba_slot(rgba, role, profile.allow_mod_hdr_headroom)?;
    let [r, g, b, _] = rgba;
    Ok(r > 1.0 || g > 1.0 || b > 1.0)
}

fn find_section(
    entries: &[Option<SectionEntry>; MAX_SECTIONS],
    kind: SectionKind,
) -> Option<SectionEntry> {
    entries
        .iter()
        .flatten()
        .find(|entry| entry.kind == kind)
        .copied()
}

fn verify_bus(bytes: &[u8], count: u32) -> Result<VerifiedHostBusBindings<'_>, LoadError> {
    let view = verify_host_bus_bindings(bytes)?;
    let header = view.header;
    let table_counts = [
        header.extern_count,
        header.action_count,
        header.control_wrap_count,
        header.material_count,
        header.entry_port_count,
    ];
    if table_counts.into_iter().try_fold(0u32, u32::checked_add) != Some(count) {
        return Err(INVALID);
    }
    // The bus stores name hashes and dense IDs. The compiler orders records by the original names.
    let mut keys = Vec::new();
    for (table, len) in table_counts.into_iter().enumerate() {
        keys.clear();
        keys.try_reserve_exact(len as usize).map_err(|_| CAPACITY)?;
        for id in 0..len {
            let index = id as usize;
            let key = match table {
                0 => {
                    let record = view.extern_slot(index).ok_or(INVALID)?;
                    if record.slot_id != id || record.secret_mask_table_offset != 0 {
                        return Err(INVALID);
                    }
                    (record.key_hash, 0)
                }
                1 => {
                    let record = view.action(index).ok_or(INVALID)?;
                    if record.action_id != id {
                        return Err(INVALID);
                    }
                    (record.key_hash, 0)
                }
                2 => {
                    let record = view.control_wrap(index).ok_or(INVALID)?;
                    if record.tag_id != id {
                        return Err(INVALID);
                    }
                    (record.controller_tag_hash, 0)
                }
                3 => (view.material(index).ok_or(INVALID)?.material_name_hash, 0),
                _ => {
                    let record = view.entry_port(index).ok_or(INVALID)?;
                    if u32::from(record.port_id) != id {
                        return Err(INVALID);
                    }
                    (record.comp_name_hash, record.port_name_hash)
                }
            };
            keys.push(key);
        }
        keys.sort_unstable();
        if keys.windows(2).any(|pair| pair.first() == pair.last()) {
            return Err(INVALID);
        }
    }
    Ok(view)
}

/// Takes a fixed-width table only after its full byte length fits in the remaining section.
fn take<'a>(remaining: &mut &'a [u8], count: usize, width: usize) -> Option<&'a [u8]> {
    let (bytes, tail) = remaining.split_at_checked(count.checked_mul(width)?)?;
    *remaining = tail;
    Some(bytes)
}

#[cfg(feature = "source")]
impl FretBundle {
    /// Compiles a package through host-supplied reads and verifies the emitted `.fretb`.
    pub fn compile_package(
        fs: &dyn fret_compiler::PackageFs,
        package_root: &str,
        workspace: Option<&fret_compiler::WorkspaceManifest>,
        options: &fret_compiler::CompileOptions,
    ) -> Result<Self, BundleError> {
        let output = fret_compiler::compile_package(fs, package_root, workspace, options);
        let bytes = output
            .fretb
            .ok_or(BundleError::Compile(output.diagnostics))?;
        let verified = VerifiedBundle::decode(&bytes, &options.mount_profile, None, |_, _| false)?;
        Ok(Self(Arc::new(OwnedBundle {
            bundle: 0..bytes.len(),
            bytes,
            verified,
        })))
    }

    /// Compiles a self-contained source module as an in-memory App with the default profile.
    pub fn compile_single_module(source: &str) -> Result<Self, BundleError> {
        let mut fs = fret_compiler::MemoryPackageFs::new();
        fs.insert_text(
            "fret.toml",
            "[package]\nname = 'app'\nversion = '0.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n",
        );
        fs.insert_text("src/main.fret", source);
        Self::compile_package(&fs, "", None, &fret_compiler::CompileOptions::default())
    }
}
