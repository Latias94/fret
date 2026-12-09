//! Canonical ABI v1 bundle and Mod archive envelopes.

#![deny(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::indexing_slicing
)]

use std::collections::{BTreeMap, btree_map::Entry};

use fret_loader::LoadError::InvalidHeaderOrDigest;
use fret_loader::{
    BundleRole, DOMAIN_CONTENT, DOMAIN_FRETPAK, EXPECTED_SECTION_VERSION, FRETB_HEADER_LEN,
    FRETB_MAGIC, FRETPAK_ENTRY_LEN, FRETPAK_HEADER_LEN, FRETPAK_MAGIC, FretbHeader, LoadError,
    MAX_FRETPAK_ENTRIES, MAX_SECTIONS, MountProfile, SECTION_ENTRY_LEN, STATIC_ADMISSION_LEN,
    SectionKind, StaticAdmissionSummary, align16, check_mod_admission_and_semver,
    verify_fretb_envelope, verify_fretpak_envelope,
};

use crate::blake3::{Blake3Hasher, blake3_128, blake3_128_domain};

const DOMAIN_PRESENTATION: &[u8; 16] = b"fretb-v1-present";
const FRETB_DIGEST_OFFSET: usize = 48;
const FRETPAK_DIGEST_OFFSET: usize = 32;

/// An encoded section with its logical element count.
#[derive(Debug)]
pub(crate) struct Section {
    pub(crate) kind: SectionKind,
    pub(crate) count: u32,
    pub(crate) bytes: Vec<u8>,
}

/// Encodes the declared resource peaks and package/target versions.
pub(crate) fn admission(value: &StaticAdmissionSummary) -> Section {
    let mut bytes = Vec::with_capacity(STATIC_ADMISSION_LEN);
    for field in [
        value.offscreen_layers,
        value.dynamic_ink_slots,
        value.dynamic_gradient_slots,
        value.dynamic_clamp_calc_slots,
        value.concurrent_anim_tracks,
        0,
    ] {
        bytes.extend_from_slice(&field.to_le_bytes());
    }
    bytes.extend_from_slice(&value.max_blur_radius_dp.to_le_bytes());
    bytes.extend_from_slice(&value.font_atlas_bytes.to_le_bytes());
    bytes.extend_from_slice(&value.texture_atlas_bytes.to_le_bytes());

    let (target_min, target_max_excl) = if value.has_target_range {
        (value.target_min_semver, value.target_max_excl_semver)
    } else {
        ([0; 3], [0; 3])
    };
    for component in value
        .pkg_semver
        .into_iter()
        .chain(target_min)
        .chain(target_max_excl)
    {
        bytes.extend_from_slice(&component.to_le_bytes());
    }
    bytes.extend_from_slice(&u16::from(value.has_target_range).to_le_bytes());
    bytes.extend_from_slice(&[0; 4]);

    Section {
        kind: SectionKind::StaticAdmission,
        count: 1,
        bytes,
    }
}

/// Emits an unsigned bundle and its presentation hash after envelope and admission checks.
pub(crate) fn bundle(
    role: BundleRole,
    binding_hash: [u8; 16],
    mut sections: Vec<Section>,
    uses_hdr_color: bool,
    host_semver: Option<[u16; 3]>,
    profile: &MountProfile,
) -> Result<(Vec<u8>, [u8; 16]), LoadError> {
    if sections.is_empty() || sections.len() > MAX_SECTIONS {
        return Err(InvalidHeaderOrDigest);
    }
    sections.sort_unstable_by_key(|section| section.kind as u16);
    let section_count = u16::try_from(sections.len()).map_err(|_| InvalidHeaderOrDigest)?;
    let dir_len = sections.len() * SECTION_ENTRY_LEN;
    let mut offset = FRETB_HEADER_LEN + dir_len;
    let total_len = sections.iter().try_fold(offset, |end, section| {
        end.checked_add(aligned(section.bytes.len())?)
            .ok_or(InvalidHeaderOrDigest)
    })?;
    let total_byte_len = u32::try_from(total_len).map_err(|_| InvalidHeaderOrDigest)?;
    let limit = match role {
        BundleRole::App => profile.max_app_bundle_bytes,
        BundleRole::Mod => profile.max_mod_bundle_bytes,
    };
    if total_byte_len > limit {
        return Err(InvalidHeaderOrDigest);
    }

    let mut directory = Vec::with_capacity(dir_len);
    let mut presentation = Blake3Hasher::new();
    presentation.update(DOMAIN_PRESENTATION);
    let version = EXPECTED_SECTION_VERSION.to_le_bytes();
    for section in &sections {
        let kind = (section.kind as u16).to_le_bytes();
        let count = section.count.to_le_bytes();
        let start = u32::try_from(offset).map_err(|_| InvalidHeaderOrDigest)?;
        let len = u32::try_from(section.bytes.len())
            .map_err(|_| InvalidHeaderOrDigest)?
            .to_le_bytes();
        directory.extend_from_slice(&kind);
        directory.extend_from_slice(&version);
        directory.extend_from_slice(&count);
        directory.extend_from_slice(&start.to_le_bytes());
        directory.extend_from_slice(&len);
        offset += aligned(section.bytes.len())?;

        if !matches!(
            section.kind,
            SectionKind::StaticAdmission | SectionKind::HostBusBindings
        ) {
            presentation.update(&kind);
            presentation.update(&version);
            presentation.update(&count);
            presentation.update(&len);
            presentation.update(&section.bytes);
        }
    }
    let presentation_hash = presentation
        .finalize()
        .first_chunk()
        .copied()
        .ok_or(InvalidHeaderOrDigest)?;

    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(total_len)
        .map_err(|_| LoadError::QuotaExceededFailClosed)?;
    bytes.extend_from_slice(&FRETB_MAGIC);
    bytes.extend_from_slice(&[role as u8, u8::from(uses_hdr_color) << 1]);
    bytes.extend_from_slice(&section_count.to_le_bytes());
    bytes.extend_from_slice(&total_byte_len.to_le_bytes());
    bytes.extend_from_slice(&binding_hash);
    bytes.extend_from_slice(&presentation_hash);
    bytes.extend_from_slice(&[0; 16]);
    bytes.extend_from_slice(&directory);
    for section in sections {
        append_aligned(&mut bytes, &section.bytes)?;
    }
    bytes.resize(total_len, 0);

    let content_hash = blake3_128_domain(
        DOMAIN_CONTENT,
        bytes
            .get(..FRETB_DIGEST_OFFSET)
            .ok_or(InvalidHeaderOrDigest)?,
        bytes.get(FRETB_HEADER_LEN..).ok_or(InvalidHeaderOrDigest)?,
    );
    bytes
        .get_mut(FRETB_DIGEST_OFFSET..FRETB_HEADER_LEN)
        .ok_or(InvalidHeaderOrDigest)?
        .copy_from_slice(&content_hash);

    verify_bundle(&bytes, Some(binding_hash), host_semver, profile)?;
    Ok((bytes, presentation_hash))
}

/// Packs a Mod bundle with unique, content-addressed assets.
pub(crate) fn archive(
    fretb: &[u8],
    assets: impl IntoIterator<Item = (u8, Vec<u8>)>,
    profile: &MountProfile,
) -> Result<Vec<u8>, LoadError> {
    // Signed bundles retain their trailer. The host verifies its signature on mount.
    let envelope_profile = MountProfile {
        require_ed25519_signature: false,
        verify_optional_signature: false,
        ..*profile
    };
    let header = verify_bundle(fretb, None, None, &envelope_profile)?;
    if header.role != BundleRole::Mod {
        return Err(InvalidHeaderOrDigest);
    }
    if profile.require_ed25519_signature && fretb.len() == header.total_byte_len as usize {
        return Err(LoadError::SignatureRequiredOrInvalid);
    }

    let mut total_len = archive_size_with(FRETPAK_HEADER_LEN, fretb.len(), profile)?;
    let mut unique = BTreeMap::new();
    for (kind, payload) in assets {
        if !(1..=5).contains(&kind) || payload.is_empty() || u32::try_from(payload.len()).is_err() {
            return Err(InvalidHeaderOrDigest);
        }
        let entry_count = unique.len() + 1;
        match unique.entry((kind, blake3_128(&payload))) {
            Entry::Vacant(entry) => {
                if entry_count >= MAX_FRETPAK_ENTRIES {
                    return Err(InvalidHeaderOrDigest);
                }
                total_len = archive_size_with(total_len, payload.len(), profile)?;
                entry.insert(payload);
            }
            Entry::Occupied(entry) if entry.get() != &payload => return Err(InvalidHeaderOrDigest),
            Entry::Occupied(_) => {}
        }
    }
    let entry_count = unique.len() + 1;
    let dir_end = FRETPAK_HEADER_LEN + entry_count * FRETPAK_ENTRY_LEN;
    let entries = std::iter::once(((0, blake3_128(fretb)), fretb)).chain(
        unique
            .iter()
            .map(|(&key, payload)| (key, payload.as_slice())),
    );

    let mut bytes = Vec::new();
    bytes
        .try_reserve_exact(total_len)
        .map_err(|_| LoadError::QuotaExceededFailClosed)?;
    bytes.extend_from_slice(&FRETPAK_MAGIC);
    bytes.extend_from_slice(&1u16.to_le_bytes());
    bytes.extend_from_slice(&[0; 2]);
    let count = u32::try_from(entry_count).map_err(|_| InvalidHeaderOrDigest)?;
    bytes.extend_from_slice(&count.to_le_bytes());
    let total_byte_len = u64::try_from(total_len).map_err(|_| InvalidHeaderOrDigest)?;
    bytes.extend_from_slice(&total_byte_len.to_le_bytes());
    bytes.extend_from_slice(&[0; 24]);

    let mut offset = dir_end;
    for ((kind, digest), payload) in entries.clone() {
        bytes.extend_from_slice(&digest);
        let start = u64::try_from(offset).map_err(|_| InvalidHeaderOrDigest)?;
        bytes.extend_from_slice(&start.to_le_bytes());
        let len = u32::try_from(payload.len()).map_err(|_| InvalidHeaderOrDigest)?;
        bytes.extend_from_slice(&len.to_le_bytes());
        bytes.extend_from_slice(&[kind, 0, 0, 0]);
        offset += aligned(payload.len())?;
    }
    let dir_digest = blake3_128_domain(
        DOMAIN_FRETPAK,
        bytes
            .get(..FRETPAK_DIGEST_OFFSET)
            .ok_or(InvalidHeaderOrDigest)?,
        bytes
            .get(FRETPAK_HEADER_LEN..dir_end)
            .ok_or(InvalidHeaderOrDigest)?,
    );
    bytes
        .get_mut(FRETPAK_DIGEST_OFFSET..FRETPAK_HEADER_LEN)
        .ok_or(InvalidHeaderOrDigest)?
        .copy_from_slice(&dir_digest);
    for (_, payload) in entries {
        append_aligned(&mut bytes, payload)?;
    }
    bytes.resize(total_len, 0);

    verify_fretpak_envelope(
        &bytes,
        profile.max_mod_pak_bytes,
        blake3_128_domain,
        blake3_128,
    )?;
    Ok(bytes)
}

fn verify_bundle(
    bytes: &[u8],
    binding_hash: Option<[u8; 16]>,
    host_semver: Option<[u16; 3]>,
    profile: &MountProfile,
) -> Result<FretbHeader, LoadError> {
    let (header, entries) =
        verify_fretb_envelope(bytes, binding_hash, profile, blake3_128_domain, |_, _| {
            false
        })?;
    let section = |kind| {
        entries
            .iter()
            .flatten()
            .find(|entry| entry.kind == kind)
            .and_then(|entry| entry.slice(bytes))
    };
    let admission_bytes = section(SectionKind::StaticAdmission).ok_or(InvalidHeaderOrDigest)?;
    let declared = StaticAdmissionSummary::decode_48b(admission_bytes, header.role)?;
    if header.role == BundleRole::Mod {
        let derived_min = super::admission::derive_min(section, profile)?;
        check_mod_admission_and_semver(
            host_semver.unwrap_or(declared.target_min_semver),
            &StaticAdmissionSummary::default(),
            &declared,
            &derived_min,
            profile,
        )?;
    } else if !declared.max_blur_radius_dp.is_finite() || declared.max_blur_radius_dp < 0.0 {
        return Err(LoadError::ModPolicyOrBoundsViolation);
    }
    Ok(header)
}

fn aligned(len: usize) -> Result<usize, LoadError> {
    align16(len).ok_or(InvalidHeaderOrDigest)
}

fn append_aligned(bytes: &mut Vec<u8>, payload: &[u8]) -> Result<(), LoadError> {
    bytes.resize(aligned(bytes.len())?, 0);
    bytes.extend_from_slice(payload);
    Ok(())
}

fn archive_size_with(
    total: usize,
    payload_len: usize,
    profile: &MountProfile,
) -> Result<usize, LoadError> {
    let padded = aligned(payload_len)?;
    let total = total
        .checked_add(FRETPAK_ENTRY_LEN)
        .and_then(|end| end.checked_add(padded))
        .ok_or(InvalidHeaderOrDigest)?;
    if u64::try_from(total).map_err(|_| InvalidHeaderOrDigest)? > profile.max_mod_pak_bytes {
        return Err(InvalidHeaderOrDigest);
    }
    Ok(total)
}

#[cfg(test)]
mod tests {
    use fret_loader::{ActionDesc, SafeBytes};

    use super::*;
    use crate::emit::host_bus::{self, HostBus};
    use crate::{CompileOptions, MemoryPackageFs, compile_package};

    fn one(kind: SectionKind, byte: u8) -> Section {
        Section {
            kind,
            count: 1,
            bytes: vec![byte],
        }
    }

    #[test]
    fn presentation_hash_survives_changes_to_non_presentation_sections() -> Result<(), LoadError> {
        let profile = MountProfile::default();
        let mut bus = HostBus::default();
        let build = |bus: &HostBus, major, template| {
            let (bus_section, hash) = host_bus::encode(bus)?;
            let summary = StaticAdmissionSummary {
                pkg_semver: [major, 0, 0],
                ..Default::default()
            };
            bundle(
                BundleRole::App,
                hash,
                vec![
                    one(SectionKind::TemplateRom, template),
                    bus_section,
                    one(SectionKind::StringAndSymPool, 1),
                    admission(&summary),
                ],
                false,
                None,
                &profile,
            )
        };
        let (before, before_hash) = build(&bus, 1, 1)?;
        bus.actions.insert(
            "select".into(),
            ActionDesc {
                key_hash: 0,
                payload_layout_hash: 0,
                action_id: 0,
                payload_byte_size: 0,
                flags: 0,
            },
        );
        let (after, after_hash) = build(&bus, 2, 1)?;
        assert_ne!(before, after);
        assert_eq!(before_hash, after_hash);
        assert_ne!(after_hash, build(&bus, 2, 2)?.1);
        Ok(())
    }

    #[test]
    fn encoded_mod_rejects_each_static_admission_undercount() -> Result<(), LoadError> {
        let mut fs = MemoryPackageFs::new();
        fs.insert_text("fret.toml", "[workspace]\nmembers = ['app', 'mod']\n");
        fs.insert_text("app/fret.toml", "[package]\nname = 'app'\nversion = '1.0.0'\nrole = 'app'\nentry = 'main.fret'\n[exports]\n'.' = 'main.fret'\n");
        fs.insert_text("app/main.fret", "@fret(1)\nexport tokens Palette { ink: Color = #fff }\nexport component Host() { row as export part card: Skin<Composite, Paint, Typography, Motion> }\n");
        fs.insert_text("mod/fret.toml", "[package]\nname = 'patch'\nversion = '1.0.0'\nrole = 'mod'\nentry = 'main.fret'\n[mod]\ntarget = 'app'\ntarget_version = '>=1.0, <2.0'\n[assets]\ninclude = ['assets/*']\n");
        fs.insert_text(
            "mod/main.fret",
            r##"@fret(1)
import { Palette } from "app"
keyframes fade { to { opacity: 1.0 } }
skin Flash { @animation(frames: fade, duration: 50ms, track: "skin") }
@mod override Host {
    part card {
        backdrop_blur: 12dp
        box_shadow: { blur: 18dp, offset_x: 2dp, color: #000 }
        bg: linear_gradient(0deg, [(with_alpha($Palette.ink, 0.5), 0%), (#000, 100%)])
        letter_spacing: min(1dp, 2dp) + 1dp
        when .hover { bg: linear_gradient(0deg, [(#fff, 0%), (#000, 100%)]) }
        @animation(frames: fade, duration: 100ms, track: "fade")
    }
}
"##,
        );
        fs.insert_bytes(
            "mod/assets/tile.png",
            b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR\0\0\0\x02\0\0\0\x02".to_vec(),
        );
        let mut font = b"\0\x01\0\0\0\x02\0\0\0\0\0\0head\0\0\0\0\0\0\0\x2c\0\0\0\x14hhea\0\0\0\0\0\0\0\x40\0\0\0\x0a".to_vec();
        font.resize(74, 0);
        font.get_mut(62..64)
            .ok_or(InvalidHeaderOrDigest)?
            .copy_from_slice(&1000u16.to_be_bytes());
        fs.insert_bytes("mod/assets/probe.ttf", font);

        let opts = CompileOptions::default();
        let output = compile_package(&fs, "mod", None, &opts);
        assert!(output.fretb.is_some(), "{:#?}", output.diagnostics);
        let encoded = output.fretb.ok_or(InvalidHeaderOrDigest)?;
        let profile = &opts.mount_profile;
        let (header, entries) =
            verify_fretb_envelope(&encoded, None, profile, blake3_128_domain, |_, _| false)?;
        let section = |kind| {
            entries
                .iter()
                .flatten()
                .find(|entry| entry.kind == kind)
                .and_then(|entry| entry.slice(&encoded))
        };
        let derived_min = crate::emit::admission::derive_min(section, profile)?;
        let sections = || {
            entries
                .iter()
                .flatten()
                .map(|entry| {
                    Ok(Section {
                        kind: entry.kind,
                        count: entry.elem_count,
                        bytes: entry.slice(&encoded).ok_or(InvalidHeaderOrDigest)?.to_vec(),
                    })
                })
                .collect::<Result<Vec<_>, LoadError>>()
        };
        let admission_bytes = section(SectionKind::StaticAdmission).ok_or(InvalidHeaderOrDigest)?;
        let declared = StaticAdmissionSummary::decode_48b(admission_bytes, BundleRole::Mod)?;
        assert_eq!(declared.offscreen_layers, 2);
        assert_eq!(declared.dynamic_ink_slots, 1);
        assert_eq!(declared.dynamic_gradient_slots, 1);
        assert_eq!(declared.dynamic_clamp_calc_slots, 1);
        assert_eq!(declared.concurrent_anim_tracks, 2);
        assert_eq!(declared.max_blur_radius_dp, 18.0);
        assert_eq!(declared.font_atlas_bytes, 74);
        assert_eq!(declared.texture_atlas_bytes, 16);
        for (name, undercount) in [
            (
                "offscreen layers",
                StaticAdmissionSummary {
                    offscreen_layers: 1,
                    ..declared
                },
            ),
            (
                "dynamic ink",
                StaticAdmissionSummary {
                    dynamic_ink_slots: 0,
                    ..declared
                },
            ),
            (
                "dynamic gradient",
                StaticAdmissionSummary {
                    dynamic_gradient_slots: 0,
                    ..declared
                },
            ),
            (
                "dynamic calc",
                StaticAdmissionSummary {
                    dynamic_clamp_calc_slots: 0,
                    ..declared
                },
            ),
            (
                "tracks",
                StaticAdmissionSummary {
                    concurrent_anim_tracks: 1,
                    ..declared
                },
            ),
            (
                "blur radius",
                StaticAdmissionSummary {
                    max_blur_radius_dp: 17.0,
                    ..declared
                },
            ),
            (
                "font bytes",
                StaticAdmissionSummary {
                    font_atlas_bytes: 73,
                    ..declared
                },
            ),
            (
                "texture bytes",
                StaticAdmissionSummary {
                    texture_atlas_bytes: 15,
                    ..declared
                },
            ),
        ] {
            assert_eq!(
                check_mod_admission_and_semver(
                    [1, 0, 0],
                    &StaticAdmissionSummary::default(),
                    &undercount,
                    &derived_min,
                    profile
                ),
                Err(LoadError::ModPolicyOrBoundsViolation),
                "{name}"
            );
            let mut sections = sections()?;
            let claim = sections
                .iter_mut()
                .find(|section| section.kind == SectionKind::StaticAdmission)
                .ok_or(InvalidHeaderOrDigest)?;
            *claim = admission(&undercount);
            assert_eq!(
                bundle(
                    BundleRole::Mod,
                    header.binding_hash,
                    sections,
                    false,
                    Some([1, 0, 0]),
                    profile
                )
                .map_err(LoadError::diagnostic_code)
                .map(|_| ()),
                Err("E613"),
                "{name}"
            );
        }
        Ok(())
    }

    #[test]
    fn archive_deduplicates_by_kind_and_digest_before_charging_bytes() -> Result<(), LoadError> {
        let profile = MountProfile::default();
        let (fretb, _) = bundle(
            BundleRole::Mod,
            [1; 16],
            vec![
                admission(&StaticAdmissionSummary {
                    has_target_range: true,
                    target_min_semver: [1, 0, 0],
                    target_max_excl_semver: [2, 0, 0],
                    ..Default::default()
                }),
                Section {
                    kind: SectionKind::StringAndSymPool,
                    count: 0,
                    bytes: vec![0; 32],
                },
                Section {
                    kind: SectionKind::ModOverrides,
                    count: 0,
                    bytes: vec![0; 16],
                },
            ],
            false,
            None,
            &profile,
        )?;
        let assets = [(2, vec![7]), (1, vec![8]), (1, vec![7]), (2, vec![7])];
        let canonical = archive(&fretb, assets.clone(), &profile)?;
        assert_eq!(SafeBytes(&canonical).u32_le(12), Some(4));

        let mut tight = MountProfile {
            max_mod_pak_bytes: canonical.len() as u64,
            ..profile
        };
        assert_eq!(
            archive(&fretb, assets.clone().into_iter().rev(), &tight)?,
            canonical
        );
        tight.max_mod_pak_bytes -= 1;
        assert_eq!(archive(&fretb, assets, &tight), Err(InvalidHeaderOrDigest));
        Ok(())
    }
}
