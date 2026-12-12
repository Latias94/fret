use std::{fmt, ops::Range, sync::Arc};

use fret_loader::{
    BundleRole, FRETPAK_ENTRY_LEN, FRETPAK_HEADER_LEN, LoadError, MountProfile, SafeBytes,
    blake3_128, blake3_128_domain, verify_fretpak_envelope,
};

use super::{BOUNDS, BundleError, CAPACITY, FretBundle, INVALID, VerifiedBundle};

/// An immutable Mod archive with content-addressed assets and its verified bundle.
#[derive(Clone)]
pub struct ModArchive {
    bundle: FretBundle,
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ImageFootprint {
    decoded_bytes: u32,
    max_dimension: u32,
}

impl fmt::Debug for ModArchive {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("ModArchive")
            .field("bundle", &self.bundle)
            .field("asset_count", &self.entries.len())
            .finish()
    }
}

impl ModArchive {
    /// Verifies the archive directory, every payload digest, and its embedded Mod `.fretb`.
    /// Signature verification fails unless a verifier is supplied when the profile requires it.
    pub fn from_fretpak(bytes: &[u8], profile: &MountProfile) -> Result<Self, BundleError> {
        Self::from_fretpak_with_signature_verifier(bytes, profile, |_, _| false)
    }

    /// Loads a `.fretpak` using the host's Ed25519 verifier for the embedded bundle.
    pub fn from_fretpak_with_signature_verifier(
        bytes: &[u8],
        profile: &MountProfile,
        verify_ed25519: impl Fn(&[u8; 80], &[u8; 64]) -> bool,
    ) -> Result<Self, BundleError> {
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
        let verified = VerifiedBundle::decode(inner, profile, None, verify_ed25519)?;
        let entries = verify_assets(bytes, bundle_range.clone())?;
        let bundle = FretBundle::snapshot(bytes, bundle_range, verified)?;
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
    pub(crate) fn enforce_profile(&self, profile: &MountProfile) -> Result<(), BundleError> {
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
    pub fn bundle(&self) -> &FretBundle {
        &self.bundle
    }

    /// Borrows a verified encoded payload by ABI kind and BLAKE3-128 digest.
    pub fn asset(&self, kind: u8, digest: &[u8; 16]) -> Option<&[u8]> {
        let record = self.entries.get(find_index(&self.entries, kind, digest)?)?;
        SafeBytes(&self.bundle.0.bytes).slice(record.offset, record.len)
    }

    /// Iterates verified icon payloads (`kind == 1`) paired with their BLAKE3-128 digests.
    pub fn icons(&self) -> impl Iterator<Item = ([u8; 16], &[u8])> + '_ {
        self.assets_by_kind(1)
    }

    /// Iterates verified cursor payloads (`kind == 5`) paired with their BLAKE3-128 digests.
    pub fn cursors(&self) -> impl Iterator<Item = ([u8; 16], &[u8])> + '_ {
        self.assets_by_kind(5)
    }

    fn assets_by_kind(&self, kind: u8) -> impl Iterator<Item = ([u8; 16], &[u8])> + '_ {
        let raw = SafeBytes(&self.bundle.0.bytes);
        self.entries
            .iter()
            .filter(move |entry| entry.kind == kind)
            .filter_map(move |entry| Some((entry.digest, raw.slice(entry.offset, entry.len)?)))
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
    } else if bytes.starts_with(b"RIFF") && raw.slice(8, 4)? == b"WEBP" {
        match raw.slice(12, 4)? {
            b"VP8X" => (
                (raw.u32_le(24)? & 0xff_ffff) + 1,
                (raw.u32_le(26)? >> 8) + 1,
            ),
            b"VP8 " => {
                if (raw.u8_at(20)? & 1) != 0 || raw.slice(23, 3)? != [0x9d, 0x01, 0x2a] {
                    return None;
                }
                (
                    u32::from(raw.u16_le(26)? & 0x3fff),
                    u32::from(raw.u16_le(28)? & 0x3fff),
                )
            }
            b"VP8L" => {
                if raw.u8_at(20)? != 0x2f {
                    return None;
                }
                let bits = raw.u32_le(21)?;
                ((bits & 0x3fff) + 1, ((bits >> 14) & 0x3fff) + 1)
            }
            _ => return None,
        }
    } else if bytes.starts_with(&[0x00, 0x00, 0x02, 0x00]) {
        cur_extent(raw)?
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

fn cur_extent(raw: SafeBytes<'_>) -> Option<(u32, u32)> {
    let count = usize::from(raw.u16_le(4)?);
    if count == 0 {
        return None;
    }
    let mut max_w = 0u32;
    let mut max_h = 0u32;
    for i in 0..count {
        let entry = 6usize.checked_add(i.checked_mul(16)?)?;
        let w = match raw.u8_at(entry)? {
            0 => 256,
            n => u32::from(n),
        };
        let h = match raw.u8_at(entry + 1)? {
            0 => 256,
            n => u32::from(n),
        };
        let size = usize::try_from(raw.u32_le(entry + 8)?).ok()?;
        let offset = usize::try_from(raw.u32_le(entry + 12)?).ok()?;
        raw.slice(offset, size)?;
        max_w = max_w.max(w);
        max_h = max_h.max(h);
    }
    Some((max_w, max_h))
}

#[cfg(test)]
mod tests {
    use super::{ImageFootprint, image_footprint};

    #[test]
    fn image_footprint_parses_vp8_vp8l_and_cur_headers() {
        let build_vp8 = |frame_tag0: u8| {
            let mut bytes = Vec::with_capacity(30);
            bytes.extend_from_slice(b"RIFF");
            bytes.extend_from_slice(&22u32.to_le_bytes());
            bytes.extend_from_slice(b"WEBPVP8 ");
            bytes.extend_from_slice(&10u32.to_le_bytes());
            bytes.extend_from_slice(&[frame_tag0, 0x00, 0x00, 0x9d, 0x01, 0x2a]);
            bytes.extend_from_slice(&320u16.to_le_bytes());
            bytes.extend_from_slice(&240u16.to_le_bytes());
            bytes
        };
        assert_eq!(
            image_footprint(&build_vp8(0x00)),
            Some(ImageFootprint {
                decoded_bytes: 320 * 240 * 4,
                max_dimension: 320,
            })
        );
        // Non-keyframe VP8 must be rejected.
        assert_eq!(image_footprint(&build_vp8(0x01)), None);

        // Minimal WebP VP8L lossless: 64x32 ((w-1) | ((h-1) << 14)).
        let mut vp8l = Vec::with_capacity(25);
        vp8l.extend_from_slice(b"RIFF");
        vp8l.extend_from_slice(&17u32.to_le_bytes());
        vp8l.extend_from_slice(b"WEBPVP8L");
        vp8l.extend_from_slice(&5u32.to_le_bytes());
        vp8l.push(0x2f);
        let bits = (64u32 - 1) | ((32u32 - 1) << 14);
        vp8l.extend_from_slice(&bits.to_le_bytes());
        assert_eq!(
            image_footprint(&vp8l),
            Some(ImageFootprint {
                decoded_bytes: 64 * 32 * 4,
                max_dimension: 64,
            })
        );

        let build_cur = |second_offset: u32| {
            let mut bytes = Vec::with_capacity(46);
            bytes.extend_from_slice(&[0x00, 0x00, 0x02, 0x00]);
            bytes.extend_from_slice(&2u16.to_le_bytes());
            // Entry 0: 32x32, 4 bytes @ offset 38
            bytes.extend_from_slice(&[32, 32, 0, 0, 0, 0, 0, 0]);
            bytes.extend_from_slice(&4u32.to_le_bytes());
            bytes.extend_from_slice(&38u32.to_le_bytes());
            // Entry 1: 0x0 => 256x256, 4 bytes @ second_offset
            bytes.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0]);
            bytes.extend_from_slice(&4u32.to_le_bytes());
            bytes.extend_from_slice(&second_offset.to_le_bytes());
            bytes.extend_from_slice(&[0u8; 8]);
            bytes
        };
        assert_eq!(
            image_footprint(&build_cur(42)),
            Some(ImageFootprint {
                decoded_bytes: 256 * 256 * 4,
                max_dimension: 256,
            })
        );
        // Out-of-bounds entry payload offset must be rejected.
        assert_eq!(image_footprint(&build_cur(999)), None);
    }
}
