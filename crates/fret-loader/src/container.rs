use crate::admission::MountProfile;
use crate::error::{LoadError, SafeBytes};

pub const FRETB_MAGIC: [u8; 8] = *b"FRETB\x00\x01\x00";
pub const FRETPAK_MAGIC: [u8; 8] = *b"FRETPAK\0";
pub const DOMAIN_CONTENT: &[u8; 16] = b"fretb-v1-content";
pub const DOMAIN_ED25519: &[u8; 16] = b"fretb-v1-ed25519";
pub const DOMAIN_HOSTABI: &[u8; 16] = b"fretb-v1-hostabi";
pub const DOMAIN_FRETPAK: &[u8; 16] = b"fretpak-v1-dir\0\0";
pub const FRETB_HEADER_LEN: usize = 64;
pub const FRETPAK_HEADER_LEN: usize = 48;
pub const FRETPAK_ENTRY_LEN: usize = 32;
pub const MAX_FRETPAK_ENTRIES: usize = 4096;
pub const SECTION_ENTRY_LEN: usize = 16;
pub const STATIC_ADMISSION_LEN: usize = 48;
pub const MAX_SECTIONS: usize = 16;
pub const EXPECTED_SECTION_VERSION: u16 = 1;
pub const CALC_POOL_INDEX_MASK: u32 = 0x07FF_FFFF;

#[inline]
pub fn align16(v: usize) -> Option<usize> {
    v.checked_add(15).map(|x| x & !15)
}

#[inline]
pub fn align16_u64(v: u64) -> Option<u64> {
    v.checked_add(15).map(|x| x & !15)
}

#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum BundleRole {
    App = 1,
    Mod = 2,
}

#[repr(u16)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SectionKind {
    StaticAdmission = 0x01,
    StringAndSymPool = 0x02,
    AssetAndFontTable = 0x03,
    TypeAndSchemaTable = 0x04,
    SizingAndCalcPool = 0x05,
    RawTokenTables = 0x06,
    InkAndGradient = 0x07,
    TextMetricsPool = 0x08,
    SkinAndKeyframe = 0x09,
    HostBusBindings = 0x0A,
    TemplateRom = 0x0B,
    I18nCatalog = 0x0C,
    FlatExprDag = 0x0D,
    ModOverrides = 0x0E,
}

impl SectionKind {
    #[inline]
    pub const fn from_u16(raw: u16) -> Option<Self> {
        match raw {
            0x01 => Some(Self::StaticAdmission),
            0x02 => Some(Self::StringAndSymPool),
            0x03 => Some(Self::AssetAndFontTable),
            0x04 => Some(Self::TypeAndSchemaTable),
            0x05 => Some(Self::SizingAndCalcPool),
            0x06 => Some(Self::RawTokenTables),
            0x07 => Some(Self::InkAndGradient),
            0x08 => Some(Self::TextMetricsPool),
            0x09 => Some(Self::SkinAndKeyframe),
            0x0A => Some(Self::HostBusBindings),
            0x0B => Some(Self::TemplateRom),
            0x0C => Some(Self::I18nCatalog),
            0x0D => Some(Self::FlatExprDag),
            0x0E => Some(Self::ModOverrides),
            _ => None,
        }
    }

    #[inline]
    pub const fn bit(self) -> u32 {
        1u32 << (self as u16)
    }
}

const REQUIRED_APP_SECTIONS: u32 = SectionKind::StaticAdmission.bit()
    | SectionKind::StringAndSymPool.bit()
    | SectionKind::HostBusBindings.bit()
    | SectionKind::TemplateRom.bit();

const REQUIRED_MOD_SECTIONS: u32 = SectionKind::StaticAdmission.bit()
    | SectionKind::StringAndSymPool.bit()
    | SectionKind::ModOverrides.bit();

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FretbHeader {
    pub role: BundleRole,
    pub signature_verified: bool,
    pub uses_hdr_color: bool,
    pub section_count: u16,
    pub total_byte_len: u32,
    pub binding_hash: [u8; 16],
    pub presentation_hash: [u8; 16],
    pub content_blake3_128: [u8; 16],
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SectionEntry {
    pub kind: SectionKind,
    pub version: u16,
    pub elem_count: u32,
    pub byte_offset: u32,
    pub byte_len: u32,
}

impl SectionEntry {
    /// Extracts this section's byte slice from the verified `.fretb` buffer.
    #[inline]
    pub fn slice<'a>(&self, raw_file: &'a [u8]) -> Option<&'a [u8]> {
        SafeBytes(raw_file).slice(self.byte_offset as usize, self.byte_len as usize)
    }
}

/// Verifies a flat 48 B-header `.fretpak` container and returns the byte `(offset, len)` of entry 0 (`.fretb`).
pub fn verify_fretpak_envelope(
    raw_pak: &[u8],
    max_mod_pak_bytes: u64,
    digest_dir_blake3_128: impl Fn(&[u8; 16], &[u8], &[u8]) -> [u8; 16],
    digest_payload_blake3_128: impl Fn(&[u8]) -> [u8; 16],
) -> Result<(usize, usize), LoadError> {
    if raw_pak.len() < FRETPAK_HEADER_LEN || (raw_pak.len() as u64) > max_mod_pak_bytes {
        return Err(LoadError::InvalidHeaderOrDigest);
    }
    let r = SafeBytes(raw_pak);
    if r.slice(0, 8) != Some(&FRETPAK_MAGIC)
        || r.u16_le(8) != Some(1)
        || r.u16_le(10) != Some(0)
        || r.u64_le(24) != Some(0)
    {
        return Err(LoadError::InvalidHeaderOrDigest);
    }
    let entry_count = r.u32_le(12).ok_or(LoadError::InvalidHeaderOrDigest)? as usize;
    let total_byte_len = r.u64_le(16).ok_or(LoadError::InvalidHeaderOrDigest)?;
    let dir_digest = r.bytes16(32).ok_or(LoadError::InvalidHeaderOrDigest)?;

    if entry_count == 0
        || entry_count > MAX_FRETPAK_ENTRIES
        || (total_byte_len % 16) != 0
        || total_byte_len != (raw_pak.len() as u64)
    {
        return Err(LoadError::InvalidHeaderOrDigest);
    }
    let dir_bytes_len = entry_count
        .checked_mul(FRETPAK_ENTRY_LEN)
        .ok_or(LoadError::InvalidHeaderOrDigest)?;
    let header_prefix = r.slice(0, 32).ok_or(LoadError::InvalidHeaderOrDigest)?;
    let dir_bytes = r
        .slice(FRETPAK_HEADER_LEN, dir_bytes_len)
        .ok_or(LoadError::InvalidHeaderOrDigest)?;
    if digest_dir_blake3_128(DOMAIN_FRETPAK, header_prefix, dir_bytes) != dir_digest {
        return Err(LoadError::InvalidHeaderOrDigest);
    }

    let mut prev_end = (FRETPAK_HEADER_LEN as u64)
        .checked_add(dir_bytes_len as u64)
        .ok_or(LoadError::InvalidHeaderOrDigest)?;
    let mut prev_asset_key: Option<(u8, [u8; 16])> = None;
    let mut bundle_span = (0usize, 0usize);
    let mut entry0_digest = [0u8; 16];

    for i in 0..entry_count {
        let off = FRETPAK_HEADER_LEN + i * FRETPAK_ENTRY_LEN;
        let digest = r.bytes16(off).ok_or(LoadError::InvalidHeaderOrDigest)?;
        let byte_off = r.u64_le(off + 16).ok_or(LoadError::InvalidHeaderOrDigest)?;
        let byte_len = r.u32_le(off + 24).ok_or(LoadError::InvalidHeaderOrDigest)?;
        let kind = r.u8_at(off + 28).ok_or(LoadError::InvalidHeaderOrDigest)?;
        if byte_len == 0 || !r.is_all_zero(off + 29, off + 32) {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
        if i == 0 {
            if kind != 0 {
                return Err(LoadError::InvalidHeaderOrDigest);
            }
            bundle_span = (
                usize::try_from(byte_off).map_err(|_| LoadError::InvalidHeaderOrDigest)?,
                byte_len as usize,
            );
            entry0_digest = digest;
        } else {
            if !(1..=5).contains(&kind) {
                return Err(LoadError::InvalidHeaderOrDigest);
            }
            let key = (kind, digest);
            if let Some(prev) = prev_asset_key
                && key <= prev
            {
                return Err(LoadError::InvalidHeaderOrDigest);
            }
            prev_asset_key = Some(key);
        }
        let expected_off = align16_u64(prev_end).ok_or(LoadError::InvalidHeaderOrDigest)?;
        if byte_off != expected_off {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
        let pad_start = usize::try_from(prev_end).map_err(|_| LoadError::InvalidHeaderOrDigest)?;
        let pad_end =
            usize::try_from(expected_off).map_err(|_| LoadError::InvalidHeaderOrDigest)?;
        if !r.is_all_zero(pad_start, pad_end) {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
        prev_end = byte_off
            .checked_add(byte_len as u64)
            .ok_or(LoadError::InvalidHeaderOrDigest)?;
        if prev_end > total_byte_len {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
    }

    let expected_total = align16_u64(prev_end).ok_or(LoadError::InvalidHeaderOrDigest)?;
    let tail_start = usize::try_from(prev_end).map_err(|_| LoadError::InvalidHeaderOrDigest)?;
    if expected_total != total_byte_len || !r.is_all_zero(tail_start, raw_pak.len()) {
        return Err(LoadError::InvalidHeaderOrDigest);
    }
    let bundle_bytes = r
        .slice(bundle_span.0, bundle_span.1)
        .ok_or(LoadError::InvalidHeaderOrDigest)?;
    if digest_payload_blake3_128(bundle_bytes) != entry0_digest {
        return Err(LoadError::InvalidHeaderOrDigest);
    }
    Ok(bundle_span)
}

/// Verifies a `.fretb` 64 B header, content digest, optional/required Ed25519 signature, and strict ascending zero-gap section directory.
pub fn verify_fretb_envelope(
    raw_file: &[u8],
    expected_binding_hash: Option<[u8; 16]>,
    profile: &MountProfile,
    digest_blake3_128: impl Fn(&[u8; 16], &[u8], &[u8]) -> [u8; 16],
    verify_ed25519: impl Fn(&[u8; 80], &[u8; 64]) -> bool,
) -> Result<(FretbHeader, [Option<SectionEntry>; MAX_SECTIONS]), LoadError> {
    if raw_file.len() < FRETB_HEADER_LEN {
        return Err(LoadError::InvalidHeaderOrDigest);
    }
    let r = SafeBytes(raw_file);
    if r.slice(0, 8) != Some(&FRETB_MAGIC) {
        return Err(LoadError::InvalidHeaderOrDigest);
    }
    let role = match r.u8_at(8) {
        Some(1) => BundleRole::App,
        Some(2) => BundleRole::Mod,
        _ => return Err(LoadError::InvalidHeaderOrDigest),
    };
    let max_bytes = match role {
        BundleRole::App => profile.max_app_bundle_bytes as usize,
        BundleRole::Mod => profile.max_mod_bundle_bytes as usize,
    };
    if raw_file.len() > max_bytes {
        return Err(LoadError::InvalidHeaderOrDigest);
    }

    let flags = r.u8_at(9).ok_or(LoadError::InvalidHeaderOrDigest)?;
    if (flags & !0b0000_0011) != 0 {
        return Err(LoadError::InvalidHeaderOrDigest);
    }
    let has_signature = (flags & 0b01) != 0;
    let uses_hdr_color = (flags & 0b10) != 0;

    if profile.require_ed25519_signature && !has_signature {
        return Err(LoadError::SignatureRequiredOrInvalid);
    }
    if role == BundleRole::Mod && uses_hdr_color && !profile.allow_mod_hdr_headroom {
        return Err(LoadError::ModPolicyOrBoundsViolation);
    }

    let section_count = r.u16_le(10).ok_or(LoadError::InvalidHeaderOrDigest)?;
    let total_byte_len = r.u32_le(12).ok_or(LoadError::InvalidHeaderOrDigest)?;
    let total_usize = total_byte_len as usize;
    let sig_tail = if has_signature { 64usize } else { 0usize };

    let body_len = total_usize
        .checked_sub(FRETB_HEADER_LEN)
        .ok_or(LoadError::InvalidHeaderOrDigest)?;
    if section_count == 0
        || (section_count as usize) > MAX_SECTIONS
        || (total_byte_len % 16) != 0
        || total_usize.checked_add(sig_tail) != Some(raw_file.len())
    {
        return Err(LoadError::InvalidHeaderOrDigest);
    }

    let binding_hash = r.bytes16(16).ok_or(LoadError::InvalidHeaderOrDigest)?;
    let presentation_hash = r.bytes16(32).ok_or(LoadError::InvalidHeaderOrDigest)?;
    let content_blake3_128 = r.bytes16(48).ok_or(LoadError::InvalidHeaderOrDigest)?;

    if let Some(expected) = expected_binding_hash
        && binding_hash != expected
    {
        return Err(LoadError::BindingOrVersionMismatch);
    }

    let header_prefix = r.slice(0, 48).ok_or(LoadError::InvalidHeaderOrDigest)?;
    let body = r
        .slice(FRETB_HEADER_LEN, body_len)
        .ok_or(LoadError::InvalidHeaderOrDigest)?;
    if digest_blake3_128(DOMAIN_CONTENT, header_prefix, body) != content_blake3_128 {
        return Err(LoadError::InvalidHeaderOrDigest);
    }

    let mut signature_verified = false;
    if has_signature && (profile.require_ed25519_signature || profile.verify_optional_signature) {
        let full_header = r.bytes64(0).ok_or(LoadError::SignatureRequiredOrInvalid)?;
        let sig_bytes = r
            .bytes64(total_usize)
            .ok_or(LoadError::SignatureRequiredOrInvalid)?;
        let mut sig_msg = [0u8; 80];
        sig_msg[..16].copy_from_slice(DOMAIN_ED25519);
        sig_msg[16..80].copy_from_slice(&full_header);
        if !verify_ed25519(&sig_msg, &sig_bytes) {
            return Err(LoadError::SignatureRequiredOrInvalid);
        }
        signature_verified = true;
    }

    let mut prev_end = FRETB_HEADER_LEN
        .checked_add((section_count as usize) * SECTION_ENTRY_LEN)
        .ok_or(LoadError::InvalidHeaderOrDigest)?;
    if prev_end > total_usize {
        return Err(LoadError::InvalidHeaderOrDigest);
    }

    let mut prev_kind_raw: u16 = 0;
    let mut seen_mask: u32 = 0;
    let mut entries = [None; MAX_SECTIONS];
    for (i, slot) in entries.iter_mut().enumerate().take(section_count as usize) {
        let ent_off = FRETB_HEADER_LEN + i * SECTION_ENTRY_LEN;
        let kind_raw = r.u16_le(ent_off).ok_or(LoadError::InvalidHeaderOrDigest)?;
        let version = r
            .u16_le(ent_off + 2)
            .ok_or(LoadError::InvalidHeaderOrDigest)?;
        let elem_cnt = r
            .u32_le(ent_off + 4)
            .ok_or(LoadError::InvalidHeaderOrDigest)?;
        let sec_off = r
            .u32_le(ent_off + 8)
            .ok_or(LoadError::InvalidHeaderOrDigest)? as usize;
        let sec_len = r
            .u32_le(ent_off + 12)
            .ok_or(LoadError::InvalidHeaderOrDigest)? as usize;

        let kind = SectionKind::from_u16(kind_raw).ok_or(LoadError::InvalidHeaderOrDigest)?;
        if version != EXPECTED_SECTION_VERSION || kind_raw <= prev_kind_raw || sec_len == 0 {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
        prev_kind_raw = kind_raw;
        seen_mask |= kind.bit();

        let expected_off = align16(prev_end).ok_or(LoadError::InvalidHeaderOrDigest)?;
        if sec_off != expected_off || !r.is_all_zero(prev_end, expected_off) {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
        prev_end = sec_off
            .checked_add(sec_len)
            .ok_or(LoadError::InvalidHeaderOrDigest)?;
        if prev_end > total_usize {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
        if kind == SectionKind::StaticAdmission && sec_len != STATIC_ADMISSION_LEN {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
        if role == BundleRole::Mod
            && matches!(
                kind,
                SectionKind::HostBusBindings | SectionKind::TemplateRom | SectionKind::I18nCatalog
            )
        {
            return Err(LoadError::ModForbiddenBinarySection);
        }
        if role == BundleRole::App && kind == SectionKind::ModOverrides {
            return Err(LoadError::InvalidHeaderOrDigest);
        }

        *slot = Some(SectionEntry {
            kind,
            version,
            elem_count: elem_cnt,
            byte_offset: sec_off as u32,
            byte_len: sec_len as u32,
        });
    }

    let expected_total = align16(prev_end).ok_or(LoadError::InvalidHeaderOrDigest)?;
    if expected_total != total_usize || !r.is_all_zero(prev_end, total_usize) {
        return Err(LoadError::InvalidHeaderOrDigest);
    }

    let required = match role {
        BundleRole::App => REQUIRED_APP_SECTIONS,
        BundleRole::Mod => REQUIRED_MOD_SECTIONS,
    };
    if (seen_mask & required) != required {
        return Err(LoadError::InvalidHeaderOrDigest);
    }

    Ok((
        FretbHeader {
            role,
            signature_verified,
            uses_hdr_color,
            section_count,
            total_byte_len,
            binding_hash,
            presentation_hash,
            content_blake3_128,
        },
        entries,
    ))
}
