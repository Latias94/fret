use fret_compiler::{CompileOptions, MemoryPackageFs};
use fret_loader::{
    DOMAIN_CONTENT, DOMAIN_ED25519, DOMAIN_FRETPAK, FIRST_NOMINAL_TYPE_ID, FRETB_HEADER_LEN,
    FRETPAK_ENTRY_LEN, FRETPAK_HEADER_LEN, OP_BRANCH_FALSE, OP_LOAD_PARAM, OP_PHI_MERGE, SafeBytes,
    TAINT_CONTAINS_SECRET, TAINT_PUBLIC, TY_BOOL_ID, TY_STRING_ID, blake3_128,
};

use super::*;

const APP: &str =
    "[package]\nname = 'app'\nversion = '1.0.0'\nrole = 'app'\nentry = 'src/main.fret'\n";
const COMPONENT: &str =
    "@fret(1)\nexport component App(active: Bool = true) {\n    text(active ? \"λ\" : \"\")\n}\n";
const STATIC_OVERRIDE: &str = "@fret(1)\n@mod override App { part card { bg: #fff } }\n";
const ONLY_BUNDLE_OFFSET: usize = FRETPAK_HEADER_LEN + FRETPAK_ENTRY_LEN;

fn build_app(source: &str) -> Result<Vec<u8>, OmegaLoadError> {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text("fret.toml", APP);
    fs.insert_text("src/main.fret", source);
    let compiled = fret_compiler::compile_package(&fs, "", None, &CompileOptions::default());
    compiled
        .fretb
        .ok_or(OmegaLoadError::Compile(compiled.diagnostics))
}

fn reseal(bytes: &mut [u8]) -> Result<(), LoadError> {
    let total = SafeBytes(bytes).u32_le(12).ok_or(INVALID)? as usize;
    let digest = blake3_128_domain(
        DOMAIN_CONTENT,
        bytes.get(..48).ok_or(INVALID)?,
        bytes.get(FRETB_HEADER_LEN..total).ok_or(INVALID)?,
    );
    bytes
        .get_mut(48..64)
        .ok_or(INVALID)?
        .copy_from_slice(&digest);
    Ok(())
}

#[test]
fn round_trips_text_constants_and_exact_source_types() -> Result<(), OmegaLoadError> {
    let bundle = OmegaBundle::compile_single_module(COMPONENT)?;
    let bytes = build_app(COMPONENT)?;
    let loaded = OmegaBundle::from_fretb(&bytes, &MountProfile::default())?;
    assert_eq!(loaded.header().role, BundleRole::App);
    assert_eq!(loaded.host_bus().ok_or(INVALID)?.header.entry_port_count, 1);
    assert!(std::ptr::eq(
        loaded.text_bytes(),
        loaded.clone().text_bytes()
    ));

    let dag = (0..bundle
        .section_entry(SectionKind::FlatExprDag)
        .ok_or(INVALID)?
        .elem_count)
        .filter_map(|id| bundle.dag(id))
        .find(|dag| dag.result_ty == TY_STRING_ID)
        .ok_or(INVALID)?;
    let source = dag
        .sources()
        .find(|source| source.opcode == OP_LOAD_PARAM)
        .ok_or(INVALID)?;
    assert_eq!(source.ty, TY_BOOL_ID);
    assert_eq!(
        dag.source_type(source.opcode, source.a, source.b),
        Some(TY_BOOL_ID)
    );
    assert_eq!(dag.reg_types.len(), dag.ops.len() / 8);
    let reg_type = |opcode| {
        dag.ops
            .as_chunks::<8>()
            .0
            .iter()
            .zip(dag.reg_types)
            .find_map(|(&[code, ..], &ty)| (code == opcode).then_some(ty))
    };
    assert_eq!(reg_type(OP_BRANCH_FALSE), Some(TY_BOOL_ID));
    assert_eq!(reg_type(OP_PHI_MERGE), Some(TY_STRING_ID));
    assert!(bundle.dag(u32::MAX).is_none());

    let text = (0..bundle.0.verified.symbols.constant_count())
        .filter_map(|id| bundle.constant(id))
        .find_map(|c| match c.value {
            ConstantValue::String(text) if text.len != 0 => Some(text),
            _ => None,
        })
        .ok_or(INVALID)?;
    assert_eq!(
        SafeBytes(bundle.text_bytes()).slice(text.byte_offset(), text.len as usize),
        Some("λ".as_bytes())
    );
    Ok(())
}

#[test]
fn verified_envelope_still_requires_the_canonical_bus_and_string_index()
-> Result<(), OmegaLoadError> {
    let profile = MountProfile::default();
    let mut bytes = build_app(COMPONENT)?;
    let bundle = OmegaBundle::from_fretb(&bytes, &profile)?;
    let offset = bundle
        .section_entry(SectionKind::StringAndSymPool)
        .ok_or(INVALID)?
        .byte_offset as usize;
    let first_index = bytes.get_mut(offset + 32).ok_or(INVALID)?;
    *first_index ^= 1;
    reseal(&mut bytes)?;
    assert!(matches!(
        OmegaBundle::from_fretb(&bytes, &profile),
        Err(OmegaLoadError::Load(LoadError::InvalidHeaderOrDigest))
    ));

    let mut bytes = build_app(COMPONENT)?;
    *bytes.get_mut(16).ok_or(INVALID)? ^= 1;
    reseal(&mut bytes)?;
    assert!(matches!(
        OmegaBundle::from_fretb(&bytes, &profile),
        Err(OmegaLoadError::Load(LoadError::BindingOrVersionMismatch))
    ));
    Ok(())
}

#[test]
fn signed_bundles_use_the_injected_verifier() -> Result<(), OmegaLoadError> {
    let mut bytes = build_app(COMPONENT)?;
    *bytes.get_mut(9).ok_or(INVALID)? |= 1;
    reseal(&mut bytes)?;
    let signature = [7; 64];
    bytes.extend_from_slice(&signature);

    let profile = MountProfile::default();
    assert!(matches!(
        OmegaBundle::from_fretb(&bytes, &profile),
        Err(OmegaLoadError::Load(LoadError::SignatureRequiredOrInvalid))
    ));
    let bundle =
        OmegaBundle::from_fretb_with_signature_verifier(&bytes, &profile, |message, sig| {
            message.starts_with(DOMAIN_ED25519)
                && message.get(16..) == bytes.get(..64)
                && sig == &signature
        })?;
    assert!(bundle.header().signature_verified);
    Ok(())
}

#[test]
fn recursive_types_cannot_make_their_own_secret_taint() -> Result<(), LoadError> {
    let mut bytes = Vec::new();
    bytes.extend_from_slice(&2u32.to_le_bytes());
    bytes.extend_from_slice(&2u32.to_le_bytes());
    bytes.extend_from_slice(&[0; 8]);
    for (kind, child_offset) in [(NominalTypeKind::List, 0u32), (NominalTypeKind::Struct, 1)] {
        bytes.extend_from_slice(&[kind as u8, TAINT_PUBLIC, 0, 0]);
        bytes.extend_from_slice(&child_offset.to_le_bytes());
        bytes.extend_from_slice(&[1, 0, 0, 0]);
    }
    bytes.extend_from_slice(&(FIRST_NOMINAL_TYPE_ID + 1).to_le_bytes());
    bytes.extend_from_slice(&FIRST_NOMINAL_TYPE_ID.to_le_bytes());
    bytes.push(0);

    let table = types::TypeTable::decode(Some((&bytes, 2)), BundleRole::App, |_| None)?;
    assert_eq!(table.taint(FIRST_NOMINAL_TYPE_ID), Some(TAINT_PUBLIC));
    for taint_offset in [17, 29] {
        *bytes.get_mut(taint_offset).ok_or(INVALID)? = TAINT_CONTAINS_SECRET;
    }
    assert!(matches!(
        types::TypeTable::decode(Some((&bytes, 2)), BundleRole::App, |_| None),
        Err(LoadError::InvalidHeaderOrDigest)
    ));
    Ok(())
}

fn build_archive(
    source: &str,
    image: Option<&[u8]>,
    profile: MountProfile,
) -> Result<Vec<u8>, OmegaLoadError> {
    let mut fs = MemoryPackageFs::new();
    fs.insert_text("fret.toml", "[workspace]\nmembers = ['app', 'mod']\n");
    fs.insert_text(
        "app/fret.toml",
        format!("{APP}[exports]\n'.' = 'src/main.fret'\n"),
    );
    fs.insert_text(
        "app/src/main.fret",
        "@fret(1)\nexport component App() { row as export part card: Skin<Paint> }\n",
    );
    fs.insert_text(
        "mod/fret.toml",
        "[package]\nname = 'patch'\nversion = '1.0.0'\nrole = 'mod'\nentry = 'src/main.fret'\n[mod]\ntarget = 'app'\ntarget_version = '>=1.0, <2.0'\n[assets]\ninclude = ['assets/*']\n",
    );
    fs.insert_text("mod/src/main.fret", source);
    if let Some(image) = image {
        fs.insert_bytes("mod/assets/tile.png", image.to_vec());
    }
    let options = CompileOptions {
        mount_profile: profile,
        ..CompileOptions::default()
    };
    let output = fret_compiler::compile_package(&fs, "mod", None, &options);
    output
        .fretpak
        .ok_or(OmegaLoadError::Compile(output.diagnostics))
}

fn reseal_bundle_only_archive(archive: &mut [u8]) -> Result<(), LoadError> {
    let length = u64::try_from(archive.len()).map_err(|_| INVALID)?;
    let (directory, bundle) = archive
        .split_at_mut_checked(ONLY_BUNDLE_OFFSET)
        .ok_or(INVALID)?;
    if SafeBytes(directory).u32_le(12) != Some(1) {
        return Err(INVALID);
    }
    reseal(bundle)?;
    let entry_len = u32::try_from(bundle.len()).map_err(|_| INVALID)?;
    let (header, entry) = directory
        .split_at_mut_checked(FRETPAK_HEADER_LEN)
        .ok_or(INVALID)?;
    header
        .get_mut(16..24)
        .ok_or(INVALID)?
        .copy_from_slice(&length.to_le_bytes());
    entry
        .get_mut(..16)
        .ok_or(INVALID)?
        .copy_from_slice(&blake3_128(bundle));
    entry
        .get_mut(24..28)
        .ok_or(INVALID)?
        .copy_from_slice(&entry_len.to_le_bytes());
    let digest = blake3_128_domain(DOMAIN_FRETPAK, header.get(..32).ok_or(INVALID)?, entry);
    header
        .get_mut(32..48)
        .ok_or(INVALID)?
        .copy_from_slice(&digest);
    Ok(())
}

#[test]
fn verifies_asset_payloads_in_a_compiler_mod_archive() -> Result<(), OmegaLoadError> {
    let profile = MountProfile::default();
    let image = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x02\0\0\0\x02";
    let mut archive = build_archive(STATIC_OVERRIDE, Some(image), profile)?;
    let loaded = OmegaArchive::from_fretpak(&archive, &profile)?;
    assert_eq!(loaded.bundle().header().role, BundleRole::Mod);
    let descriptor = loaded.bundle().asset(0).ok_or(INVALID)?;
    assert_eq!(
        loaded.asset(descriptor.kind, &descriptor.digest),
        Some(image.as_slice())
    );
    let tighter = MountProfile {
        max_texture_dimension: 1,
        ..profile
    };
    assert!(matches!(
        OmegaArchive::from_fretpak(&archive, &tighter),
        Err(OmegaLoadError::Load(LoadError::ModPolicyOrBoundsViolation))
    ));
    assert!(matches!(
        loaded.enforce_profile(&tighter),
        Err(OmegaLoadError::Load(LoadError::ModPolicyOrBoundsViolation))
    ));
    let exact = MountProfile {
        max_mod_pak_bytes: archive.len() as u64,
        max_mod_bundle_bytes: loaded.bundle().header().total_byte_len,
        max_texture_dimension: 2,
        ..profile
    };
    loaded.enforce_profile(&exact)?;
    for tighter in [
        MountProfile {
            max_mod_pak_bytes: exact.max_mod_pak_bytes - 1,
            ..exact
        },
        MountProfile {
            max_mod_bundle_bytes: exact.max_mod_bundle_bytes - 1,
            ..exact
        },
    ] {
        assert!(matches!(
            loaded.enforce_profile(&tighter),
            Err(OmegaLoadError::Load(LoadError::InvalidHeaderOrDigest))
        ));
    }

    let payload_offset = SafeBytes(&archive)
        .u64_le(FRETPAK_HEADER_LEN + FRETPAK_ENTRY_LEN + 16)
        .ok_or(INVALID)? as usize;
    *archive.get_mut(payload_offset).ok_or(INVALID)? ^= 1;
    assert!(matches!(
        OmegaArchive::from_fretpak(&archive, &profile),
        Err(OmegaLoadError::Load(LoadError::InvalidHeaderOrDigest))
    ));
    Ok(())
}

#[test]
fn rechecks_the_signature_state_under_a_tighter_profile() -> Result<(), OmegaLoadError> {
    let optional = MountProfile::default();
    let required = MountProfile {
        require_ed25519_signature: true,
        ..optional
    };
    let skip_verification = MountProfile {
        verify_optional_signature: false,
        ..optional
    };
    let mut bytes = build_archive(STATIC_OVERRIDE, None, optional)?;
    let unsigned = OmegaArchive::from_fretpak(&bytes, &skip_verification)?;
    unsigned.enforce_profile(&optional)?;
    assert!(matches!(
        unsigned.enforce_profile(&required),
        Err(OmegaLoadError::Load(LoadError::SignatureRequiredOrInvalid))
    ));

    let signature = [7; 64];
    *bytes.get_mut(ONLY_BUNDLE_OFFSET + 9).ok_or(INVALID)? |= 1;
    bytes.extend_from_slice(&signature);
    reseal_bundle_only_archive(&mut bytes)?;
    let unverified = OmegaArchive::from_fretpak(&bytes, &skip_verification)?;
    for profile in [optional, required] {
        assert!(matches!(
            unverified.enforce_profile(&profile),
            Err(OmegaLoadError::Load(LoadError::SignatureRequiredOrInvalid))
        ));
    }
    let verified =
        OmegaArchive::from_fretpak_with_signature_verifier(&bytes, &optional, |message, sig| {
            message.starts_with(DOMAIN_ED25519) && sig == &signature
        })?;
    verified.enforce_profile(&required)?;
    assert!(matches!(
        verified.enforce_profile(&MountProfile {
            max_mod_bundle_bytes: verified.bundle().header().total_byte_len,
            ..required
        }),
        Err(OmegaLoadError::Load(LoadError::InvalidHeaderOrDigest))
    ));
    Ok(())
}

#[test]
fn rechecks_hdr_colors_and_environment_reads_even_without_the_header_hint()
-> Result<(), OmegaLoadError> {
    let sdr = MountProfile::default();
    let hdr = MountProfile {
        allow_mod_hdr_headroom: true,
        ..sdr
    };
    for red in ["2.0", "$env.hdr_headroom"] {
        let source = format!(
            "@fret(1)\n@mod override App {{ part card {{ bg: linear_rgba({red}, 0.1, 0.1, 1.0) }} }}\n"
        );
        let mut bytes = build_archive(&source, None, hdr)?;
        *bytes.get_mut(ONLY_BUNDLE_OFFSET + 9).ok_or(INVALID)? &= !2;
        reseal_bundle_only_archive(&mut bytes)?;
        let loaded = OmegaArchive::from_fretpak(&bytes, &hdr)?;
        assert!(!loaded.bundle().header().uses_hdr_color);
        assert!(matches!(
            loaded.enforce_profile(&sdr),
            Err(OmegaLoadError::Load(LoadError::ModPolicyOrBoundsViolation))
        ));
    }
    Ok(())
}
