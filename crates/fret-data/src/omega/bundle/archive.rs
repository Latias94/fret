use std::{fmt, ops::Range, sync::Arc};

use fret_loader::{
    BundleRole, FRETPAK_ENTRY_LEN, FRETPAK_HEADER_LEN, LoadError, MountProfile, SafeBytes,
    blake3_128, blake3_128_domain, verify_fretpak_envelope,
};

use super::{BOUNDS, CAPACITY, INVALID, OmegaBundle, OmegaLoadError, VerifiedBundle};

/// An immutable Mod archive with content-addressed assets and its verified bundle.
#[derive(Clone)]
pub struct OmegaArchive {
    bundle: OmegaBundle,
    entries: Arc<Vec<AssetEntry>>,
    max_image_dimension: u32,
}

#[derive(Clone, Copy)]
struct AssetEntry {
    kind: u8,
    digest: [u8; 16],
    offset: usize,
    len: usize,
}

#[derive(Clone, Copy)]
struct ImageFootprint {
    decoded_bytes: u32,
    max_dimension: u32,
}

impl fmt::Debug for OmegaArchive {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("OmegaArchive")
            .field("bundle", &self.bundle)
            .field("asset_count", &self.entries.len())
            .finish()
    }
}

impl OmegaArchive {
    /// Verifies the archive directory, every payload digest, and its embedded Mod `.fretb`.
    /// Signature verification fails unless a verifier is supplied when the profile requires it.
    pub fn from_fretpak(bytes: &[u8], profile: &MountProfile) -> Result<Self, OmegaLoadError> {
        Self::from_fretpak_with_signature_verifier(bytes, profile, |_, _| false)
    }

    /// Loads a `.fretpak` using the host's Ed25519 verifier for the embedded bundle.
    pub fn from_fretpak_with_signature_verifier(
        bytes: &[u8],
        profile: &MountProfile,
        verify_ed25519: impl Fn(&[u8; 80], &[u8; 64]) -> bool,
    ) -> Result<Self, OmegaLoadError> {
        let (start, len) = verify_fretpak_envelope(
            bytes,
            profile.max_mod_pak_bytes,
            blake3_128_domain,
            blake3_128,
        )?;
        let bundle_range = start..start.checked_add(len).ok_or(INVALID)?;
        let inner = bytes.get(bundle_range.clone()).ok_or(INVALID)?;
        if SafeBytes(inner).u8_at(8) != Some(BundleRole::Mod as u8) {
            return Err(INVALID.into());
        }
        let verified = VerifiedBundle::decode(inner, profile, verify_ed25519)?;
        let entries = verify_assets(bytes, bundle_range.clone())?;
        let bundle = OmegaBundle::snapshot(bytes, bundle_range, verified)?;
        // Several bundle descriptors can resolve to one archived payload.
        let mut footprints = Vec::new();
        footprints
            .try_reserve_exact(entries.len())
            .map_err(|_| CAPACITY)?;
        footprints.resize(entries.len(), None);
        let mut max_image_dimension = 0;
        for id in 0..bundle.asset_count() {
            let descriptor = bundle.asset(id).ok_or(INVALID)?;
            let index = find_index(&entries, descriptor.kind, &descriptor.digest).ok_or(INVALID)?;
            let entry = entries.get(index).ok_or(INVALID)?;
            if entry.len != descriptor.byte_len as usize {
                return Err(INVALID.into());
            }
            if matches!(entry.kind, 1 | 2 | 5) {
                let cached = footprints.get_mut(index).ok_or(INVALID)?;
                let footprint = match *cached {
                    Some(footprint) => footprint,
                    None => {
                        let payload = SafeBytes(bytes)
                            .slice(entry.offset, entry.len)
                            .ok_or(INVALID)?;
                        let footprint = image_footprint(payload).ok_or(BOUNDS)?;
                        *cached = Some(footprint);
                        max_image_dimension = max_image_dimension.max(footprint.max_dimension);
                        footprint
                    }
                };
                if footprint.decoded_bytes > descriptor.decoded_bytes
                    || (footprint.max_dimension == 0
                        && !bundle
                            .string(descriptor.path_id)
                            .is_some_and(|path| path.ends_with(".svg")))
                {
                    return Err(BOUNDS.into());
                }
            }
        }
        let archive = Self {
            bundle,
            entries: Arc::new(entries),
            max_image_dimension,
        };
        archive.enforce_profile(profile)?;
        Ok(archive)
    }

    /// Checks current container limits and signature policy using the evidence from loading.
    /// Resource admission against the host and existing Mods is a mount check.
    pub(crate) fn enforce_profile(&self, profile: &MountProfile) -> Result<(), OmegaLoadError> {
        let owned = &self.bundle.0;
        let len = owned.bundle.len() as u64;
        if owned.bytes.len() as u64 > profile.max_mod_pak_bytes
            || len > u64::from(profile.max_mod_bundle_bytes)
        {
            return Err(INVALID.into());
        }
        let header = owned.verified.header;
        let signed = len > u64::from(header.total_byte_len);
        if !header.signature_verified
            && (profile.require_ed25519_signature || (profile.verify_optional_signature && signed))
        {
            return Err(LoadError::SignatureRequiredOrInvalid.into());
        }
        if self.max_image_dimension > profile.max_texture_dimension
            || (!profile.allow_mod_hdr_headroom && owned.verified.requires_hdr)
        {
            return Err(BOUNDS.into());
        }
        Ok(())
    }

    /// Borrows the verified Mod bundle. A clone shares the archive's backing storage.
    pub fn bundle(&self) -> &OmegaBundle {
        &self.bundle
    }

    /// Borrows a verified encoded payload by ABI kind and BLAKE3-128 digest.
    pub fn asset(&self, kind: u8, digest: &[u8; 16]) -> Option<&[u8]> {
        let record = self.entries.get(find_index(&self.entries, kind, digest)?)?;
        SafeBytes(&self.bundle.0.bytes).slice(record.offset, record.len)
    }
}

fn verify_assets(bytes: &[u8], bundle: Range<usize>) -> Result<Vec<AssetEntry>, LoadError> {
    let raw = SafeBytes(bytes);
    let count = (raw.u32_le(12).ok_or(INVALID)? as usize)
        .checked_sub(1)
        .ok_or(INVALID)?;
    let directory = raw
        .slice(
            FRETPAK_HEADER_LEN + FRETPAK_ENTRY_LEN,
            count.checked_mul(FRETPAK_ENTRY_LEN).ok_or(INVALID)?,
        )
        .ok_or(INVALID)?;
    let mut entries = Vec::new();
    entries.try_reserve_exact(count).map_err(|_| CAPACITY)?;
    for entry in directory.as_chunks::<FRETPAK_ENTRY_LEN>().0 {
        let entry = SafeBytes(entry);
        let asset = AssetEntry {
            digest: entry.bytes16(0).ok_or(INVALID)?,
            offset: usize::try_from(entry.u64_le(16).ok_or(INVALID)?).map_err(|_| INVALID)?,
            len: entry.u32_le(24).ok_or(INVALID)? as usize,
            kind: entry.u8_at(28).ok_or(INVALID)?,
        };
        if asset.offset < bundle.end
            || blake3_128(raw.slice(asset.offset, asset.len).ok_or(INVALID)?) != asset.digest
        {
            return Err(INVALID);
        }
        entries.push(asset);
    }
    Ok(entries)
}

fn find_index(entries: &[AssetEntry], kind: u8, digest: &[u8; 16]) -> Option<usize> {
    entries
        .binary_search_by_key(&(kind, *digest), |entry| (entry.kind, entry.digest))
        .ok()
}

// Match the compiler's texture footprint using only the archived format header.
fn image_footprint(bytes: &[u8]) -> Option<ImageFootprint> {
    let raw = SafeBytes(bytes);
    let (width, height) = if bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        if raw.slice(8, 8)? != b"\0\0\0\rIHDR" {
            return None;
        }
        (read_be_u32(raw, 16)?, read_be_u32(raw, 20)?)
    } else if bytes.starts_with(b"\xabKTX 20\xbb\r\n\x1a\n") {
        (raw.u32_le(20)?, raw.u32_le(24)?)
    } else if bytes.starts_with(b"RIFF") && raw.slice(8, 8)? == b"WEBPVP8X" {
        (
            (raw.u32_le(24)? & 0xff_ffff) + 1,
            (raw.u32_le(26)? >> 8) + 1,
        )
    } else if bytes.starts_with(&[0xff, 0xd8]) {
        jpeg_extent(raw)?
    } else if std::str::from_utf8(bytes).ok()?.contains("<svg") {
        // The host owns rasterization and its eventual allocation for vector assets.
        return Some(ImageFootprint {
            decoded_bytes: 0,
            max_dimension: 0,
        });
    } else {
        return None;
    };
    if width == 0 || height == 0 {
        return None;
    }
    Some(ImageFootprint {
        decoded_bytes: width.checked_mul(height)?.checked_mul(4)?,
        max_dimension: width.max(height),
    })
}

fn read_be_u32(raw: SafeBytes<'_>, offset: usize) -> Option<u32> {
    Some(u32::from_be_bytes(raw.slice(offset, 4)?.try_into().ok()?))
}

fn read_be_u16(raw: SafeBytes<'_>, offset: usize) -> Option<u16> {
    Some(u16::from_be_bytes(raw.slice(offset, 2)?.try_into().ok()?))
}

fn jpeg_extent(raw: SafeBytes<'_>) -> Option<(u32, u32)> {
    let mut offset = 2usize;
    while let [0xff, marker] = raw.slice(offset, 2)? {
        let len = usize::from(read_be_u16(raw, offset + 2)?);
        if len < 2 || *marker == 0xda {
            return None;
        }
        if matches!(marker, 0xc0..=0xc3) {
            if len < 8 {
                return None;
            }
            let height = read_be_u16(raw, offset + 5)?;
            let width = read_be_u16(raw, offset + 7)?;
            return Some((u32::from(width), u32::from(height)));
        }
        offset = offset.checked_add(len + 2)?;
    }
    None
}
