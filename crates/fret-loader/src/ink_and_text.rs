use crate::admission::PoolRelocationBase;
use crate::container::{BundleRole, CALC_POOL_INDEX_MASK};
use crate::error::{LoadError, SafeBytes};

const DYNAMIC_INK_BIT: u32 = 1 << 31;
const TOKEN_INK_BIT: u32 = 1 << 30;
const INK_TAG_MASK: u32 = DYNAMIC_INK_BIT | TOKEN_INK_BIT;
const GRADIENT_INK_BITS: u32 = DYNAMIC_INK_BIT | TOKEN_INK_BIT;
const GRADIENT_DYNAMIC_BIT: u32 = 1 << 29;
const GRADIENT_INDEX_MASK: u32 = 0x1FFF_FFFF;
const INK_INDEX_MASK: u32 = !INK_TAG_MASK;

pub const GRADIENT_TEMPLATE_LEN: usize = 80;
pub const BG_IMAGE_TEMPLATE_LEN: usize = 32;

/// Validates a premultiplied/linear static RGBA slot (`0x06` / `0x07`).
#[inline]
pub fn verify_static_rgba_slot(
    rgba: [f32; 4],
    role: BundleRole,
    allow_mod_hdr: bool,
) -> Result<(), LoadError> {
    let [r, g, b, a] = rgba;
    if !r.is_finite()
        || !g.is_finite()
        || !b.is_finite()
        || !a.is_finite()
        || r < 0.0
        || g < 0.0
        || b < 0.0
        || !(0.0..=1.0).contains(&a)
    {
        return Err(LoadError::ModPolicyOrBoundsViolation);
    }
    if role == BundleRole::Mod && !allow_mod_hdr && (r > 1.0 || g > 1.0 || b > 1.0) {
        return Err(LoadError::ModPolicyOrBoundsViolation);
    }
    Ok(())
}

/// Four-state 32-bit ink slot handle (`0b00` static RGBA, `0b01` color token, `0b10` dynamic slot, `0b11` gradient with `bit 29` dynamic flag).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct InkSlotId(pub u32);

impl InkSlotId {
    #[inline]
    pub const fn from_static_rgba(index: u32) -> Self {
        Self(index & INK_INDEX_MASK)
    }

    #[inline]
    pub const fn from_token(schema: u8, slot: u16) -> Self {
        Self(TOKEN_INK_BIT | ((schema as u32) << 16) | (slot as u32))
    }

    #[inline]
    pub const fn from_dynamic_slot(index: u32) -> Self {
        Self(DYNAMIC_INK_BIT | (index & INK_INDEX_MASK))
    }

    #[inline]
    pub const fn from_gradient(index: u32, is_dynamic_slot: bool) -> Self {
        let dyn_bit = if is_dynamic_slot {
            GRADIENT_DYNAMIC_BIT
        } else {
            0
        };
        Self(GRADIENT_INK_BITS | dyn_bit | (index & GRADIENT_INDEX_MASK))
    }

    #[inline]
    pub const fn is_token(self) -> bool {
        (self.0 & INK_TAG_MASK) == TOKEN_INK_BIT
    }

    #[inline]
    pub const fn is_dynamic(self) -> bool {
        (self.0 & INK_TAG_MASK) == DYNAMIC_INK_BIT
    }

    #[inline]
    pub const fn is_gradient(self) -> bool {
        (self.0 & INK_TAG_MASK) == GRADIENT_INK_BITS
    }

    #[inline]
    pub const fn gradient_slot(self) -> Option<(bool, usize)> {
        if self.is_gradient() {
            Some((
                (self.0 & GRADIENT_DYNAMIC_BIT) != 0,
                (self.0 & GRADIENT_INDEX_MASK) as usize,
            ))
        } else {
            None
        }
    }

    #[inline]
    pub const fn as_token(self) -> Option<(u8, u16)> {
        if self.is_token() {
            Some((((self.0 >> 16) & 0xFF) as u8, (self.0 & 0xFFFF) as u16))
        } else {
            None
        }
    }

    #[inline]
    pub const fn pool_index(self) -> usize {
        (self.0 & INK_INDEX_MASK) as usize
    }
}

/// Verifies and relocates an offline ROM `InkSlotId` (forbids `0b10` dynamic inks, dynamic gradients, and nested gradients when `!allow_gradient`).
pub fn verify_and_relocate_rom_ink(
    raw: InkSlotId,
    allow_gradient: bool,
    local_rgba_len: u32,
    local_gradient_len: u32,
    reloc: &PoolRelocationBase,
    resolve_color_token: impl Fn(u8, u16) -> Option<(u8, u16)>,
) -> Result<InkSlotId, LoadError> {
    if raw.is_dynamic() {
        return Err(LoadError::ModPolicyOrBoundsViolation);
    }
    if let Some((is_dyn, idx)) = raw.gradient_slot() {
        let idx_u32 = idx as u32;
        if !allow_gradient || is_dyn || idx_u32 >= local_gradient_len {
            return Err(LoadError::ModPolicyOrBoundsViolation);
        }
        let global_idx = reloc
            .static_grad_base
            .checked_add(idx_u32)
            .filter(|&v| v <= GRADIENT_INDEX_MASK)
            .ok_or(LoadError::QuotaExceededFailClosed)?;
        return Ok(InkSlotId::from_gradient(global_idx, false));
    }
    if let Some((local_schema, local_slot)) = raw.as_token() {
        if (raw.0 & 0x3F00_0000) != 0 || local_schema < 2 {
            return Err(LoadError::TokenAbiMismatch);
        }
        let (global_schema, global_slot) = resolve_color_token(local_schema, local_slot)
            .filter(|&(gs, _)| gs >= 2)
            .ok_or(LoadError::TokenAbiMismatch)?;
        return Ok(InkSlotId::from_token(global_schema, global_slot));
    }
    let local_idx = raw.pool_index() as u32;
    if local_idx >= local_rgba_len {
        return Err(LoadError::InvalidHeaderOrDigest);
    }
    let global_idx = reloc
        .static_ink_base
        .checked_add(local_idx)
        .filter(|&v| v <= INK_INDEX_MASK)
        .ok_or(LoadError::QuotaExceededFailClosed)?;
    Ok(InkSlotId::from_static_rgba(global_idx))
}

/// Decoded and relocated `0x07` `GradientTemplateDesc` (`80 B = 5 × 16 B`, `§3.4`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GradientTemplateDesc {
    pub kind: u8,
    pub stop_count: u8,
    pub flags: u16,
    pub angle_or_from_rad: f32,
    pub center_x: f32,
    pub center_y: f32,
    pub stops_ink: [InkSlotId; 8],
    pub stops_pos: [f32; 8],
}

impl GradientTemplateDesc {
    pub fn decode_verify_and_relocate(
        raw: &[u8],
        local_rgba_len: u32,
        reloc: &PoolRelocationBase,
        resolve_color_token: impl Fn(u8, u16) -> Option<(u8, u16)>,
    ) -> Result<Self, LoadError> {
        if raw.len() != GRADIENT_TEMPLATE_LEN {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
        let r = SafeBytes(raw);
        let kind = r.u8_at(0).ok_or(LoadError::InvalidHeaderOrDigest)?;
        let stop_count = r.u8_at(1).ok_or(LoadError::InvalidHeaderOrDigest)?;
        let flags = r.u16_le(2).ok_or(LoadError::InvalidHeaderOrDigest)?;
        let angle_or_from_rad = r.f32_le(4).ok_or(LoadError::InvalidHeaderOrDigest)?;
        let center_x = r.f32_le(8).ok_or(LoadError::InvalidHeaderOrDigest)?;
        let center_y = r.f32_le(12).ok_or(LoadError::InvalidHeaderOrDigest)?;

        if kind > 2
            || !(2..=8).contains(&stop_count)
            || (flags & !1) != 0
            || !angle_or_from_rad.is_finite()
            || !center_x.is_finite()
            || !center_y.is_finite()
        {
            return Err(LoadError::ModPolicyOrBoundsViolation);
        }

        let mut stops_ink = [InkSlotId(0); 8];
        let mut stops_pos = [0.0f32; 8];
        let used = stop_count as usize;
        let mut prev_pos = 0.0f32;
        for i in 0..8 {
            let raw_ink = r
                .u32_le(16 + i * 4)
                .ok_or(LoadError::InvalidHeaderOrDigest)?;
            let raw_pos_bits = r
                .u32_le(48 + i * 4)
                .ok_or(LoadError::InvalidHeaderOrDigest)?;
            if i < used {
                // Gradient stops forbid nested gradients (allow_gradient = false) and dynamic inks.
                let ink_slot = stops_ink
                    .get_mut(i)
                    .ok_or(LoadError::InvalidHeaderOrDigest)?;
                *ink_slot = verify_and_relocate_rom_ink(
                    InkSlotId(raw_ink),
                    false,
                    local_rgba_len,
                    0,
                    reloc,
                    &resolve_color_token,
                )?;
                let pos = f32::from_bits(raw_pos_bits);
                if !pos.is_finite() || !(0.0..=1.0).contains(&pos) || (i > 0 && pos < prev_pos) {
                    return Err(LoadError::ModPolicyOrBoundsViolation);
                }
                prev_pos = pos;
                let pos_slot = stops_pos
                    .get_mut(i)
                    .ok_or(LoadError::InvalidHeaderOrDigest)?;
                *pos_slot = pos;
            } else if raw_ink != 0 || raw_pos_bits != 0 {
                return Err(LoadError::InvalidHeaderOrDigest);
            }
        }

        Ok(Self {
            kind,
            stop_count,
            flags,
            angle_or_from_rad,
            center_x,
            center_y,
            stops_ink,
            stops_pos,
        })
    }
}

/// Decoded and relocated `0x07` `BgImageTemplateDesc` (`32 B = 2 × 16 B`, `§3.4`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BgImageTemplateDesc {
    pub asset_id: u32,
    pub tint: InkSlotId,
    pub fit: u8,
    pub repeat: u8,
    pub sampling: u8,
    pub flags: u8,
    pub slice_top: f32,
    pub slice_bottom: f32,
    pub slice_start: f32,
    pub slice_end: f32,
}

impl BgImageTemplateDesc {
    pub fn decode_verify_and_relocate(
        raw: &[u8],
        local_asset_len: u32,
        local_rgba_len: u32,
        reloc: &PoolRelocationBase,
        resolve_color_token: impl Fn(u8, u16) -> Option<(u8, u16)>,
    ) -> Result<Self, LoadError> {
        if raw.len() != BG_IMAGE_TEMPLATE_LEN {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
        let r = SafeBytes(raw);
        let local_asset = r.u32_le(0).ok_or(LoadError::InvalidHeaderOrDigest)?;
        let raw_tint = r.u32_le(4).ok_or(LoadError::InvalidHeaderOrDigest)?;
        let fit = r.u8_at(8).ok_or(LoadError::InvalidHeaderOrDigest)?;
        let repeat = r.u8_at(9).ok_or(LoadError::InvalidHeaderOrDigest)?;
        let sampling = r.u8_at(10).ok_or(LoadError::InvalidHeaderOrDigest)?;
        let flags = r.u8_at(11).ok_or(LoadError::InvalidHeaderOrDigest)?;
        let reserved = r.u32_le(12).ok_or(LoadError::InvalidHeaderOrDigest)?;
        let slice_top = r.f32_le(16).ok_or(LoadError::InvalidHeaderOrDigest)?;
        let slice_bottom = r.f32_le(20).ok_or(LoadError::InvalidHeaderOrDigest)?;
        let slice_start = r.f32_le(24).ok_or(LoadError::InvalidHeaderOrDigest)?;
        let slice_end = r.f32_le(28).ok_or(LoadError::InvalidHeaderOrDigest)?;

        if flags != 0 || reserved != 0 || fit > 3 || repeat > 3 || sampling > 1 {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
        if local_asset >= local_asset_len {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
        let asset_id = reloc
            .asset_base
            .checked_add(local_asset)
            .ok_or(LoadError::QuotaExceededFailClosed)?;
        let tint = verify_and_relocate_rom_ink(
            InkSlotId(raw_tint),
            false,
            local_rgba_len,
            0,
            reloc,
            resolve_color_token,
        )?;
        if !slice_top.is_finite()
            || !slice_bottom.is_finite()
            || !slice_start.is_finite()
            || !slice_end.is_finite()
            || slice_top < 0.0
            || slice_bottom < 0.0
            || slice_start < 0.0
            || slice_end < 0.0
        {
            return Err(LoadError::ModPolicyOrBoundsViolation);
        }

        Ok(Self {
            asset_id,
            tint,
            fit,
            repeat,
            sampling,
            flags,
            slice_top,
            slice_bottom,
            slice_start,
            slice_end,
        })
    }
}

/// Decoded and relocated 64-byte (4 consecutive `RawTokenSlot`) `TextStyle` composite token (`§3.3`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextStyleTokenSlots {
    pub present_mask: u32,
    pub font_family_id: u32,
    pub font_weight: u16,
    pub locale_id: u16,
    pub font_style: u8,
    pub font_numeric: u8,
    pub overflow_wrap: u8,
    pub font_size_parts: (u32, u32),
    pub line_height_bits: u32,
    pub letter_spacing_parts: (u32, u32),
}

pub const LEN_TAG_PX: u32 = 3;
pub const LEN_TAG_DP: u32 = 4;
pub const LEN_TAG_REM: u32 = 5;
pub const LEN_TAG_VW: u32 = 11;
pub const LEN_TAG_VH: u32 = 12;
pub const LEN_TAG_VMIN: u32 = 13;
pub const LEN_TAG_VMAX: u32 = 14;
pub const LEN_TAG_STATIC_CALC: u32 = 15;

#[inline]
fn is_viewport_len_tag(tag: u32) -> bool {
    matches!(tag, LEN_TAG_VW | LEN_TAG_VH | LEN_TAG_VMIN | LEN_TAG_VMAX)
}

#[inline]
fn is_valid_non_percent_len_tag(tag: u32) -> bool {
    matches!(
        tag,
        LEN_TAG_PX | LEN_TAG_DP | LEN_TAG_REM | LEN_TAG_STATIC_CALC
    ) || is_viewport_len_tag(tag)
}

impl TextStyleTokenSlots {
    #[allow(clippy::too_many_arguments)]
    pub fn decode_verify_and_relocate(
        s: [[u32; 4]; 4],
        local_font_len: u32,
        local_calc_len: u32,
        reloc: &PoolRelocationBase,
        role: BundleRole,
        resolve_interned_locale: impl Fn(u16) -> Option<u16>,
        calc_flags_of: impl Fn(u32) -> Option<(bool, bool)>,
    ) -> Result<Self, LoadError> {
        if s[3] != [0, 0, 0, 0]
            || s[1][3] != 0
            || s[2][2] != 0
            || s[2][3] != 0
            || (s[0][0] & !0x01FF) != 0
            || (s[0][3] & 0xFF00_0000) != 0
        {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
        let pm = s[0][0];
        let mut font_family_id = s[0][1];
        let font_weight = (s[0][2] & 0xFFFF) as u16;
        let mut locale_id = (s[0][2] >> 16) as u16;
        let font_style = (s[0][3] & 0xFF) as u8;
        let font_numeric = ((s[0][3] >> 8) & 0xFF) as u8;
        let overflow_wrap = ((s[0][3] >> 16) & 0xFF) as u8;

        if ((pm & (1 << 0)) == 0 && font_family_id != 0)
            || ((pm & (1 << 1)) == 0 && (s[1][0] != 0 || s[1][1] != 0))
            || ((pm & (1 << 2)) == 0 && font_weight != 0)
            || ((pm & (1 << 3)) == 0 && s[1][2] != 0)
            || ((pm & (1 << 4)) == 0 && font_style != 0)
            || ((pm & (1 << 5)) == 0 && font_numeric != 0)
            || ((pm & (1 << 6)) == 0 && (s[2][0] != 0 || s[2][1] != 0))
            || ((pm & (1 << 7)) == 0 && locale_id != 0)
            || ((pm & (1 << 8)) == 0 && overflow_wrap != 0)
        {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
        if font_style > 1 || font_numeric > 1 || overflow_wrap > 1 {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
        if (pm & (1 << 0)) != 0 {
            if font_family_id >= local_font_len {
                return Err(LoadError::InvalidHeaderOrDigest);
            }
            font_family_id = reloc
                .font_base
                .checked_add(font_family_id)
                .ok_or(LoadError::QuotaExceededFailClosed)?;
        }

        let mut font_size_parts = (s[1][0], s[1][1]);
        if (pm & (1 << 1)) != 0 {
            let (tag, raw) = font_size_parts;
            if !is_valid_non_percent_len_tag(tag)
                || (role == BundleRole::Mod && is_viewport_len_tag(tag))
            {
                return Err(LoadError::ModPolicyOrBoundsViolation);
            }
            if tag == LEN_TAG_STATIC_CALC {
                let (has_pct, has_vp) = (raw < local_calc_len)
                    .then(|| calc_flags_of(raw))
                    .flatten()
                    .ok_or(LoadError::ModPolicyOrBoundsViolation)?;
                if has_pct || (role == BundleRole::Mod && has_vp) {
                    return Err(LoadError::ModPolicyOrBoundsViolation);
                }
                let global_calc = reloc
                    .calc_base
                    .checked_add(raw)
                    .filter(|&v| v <= CALC_POOL_INDEX_MASK)
                    .ok_or(LoadError::QuotaExceededFailClosed)?;
                font_size_parts = (tag, global_calc);
            } else {
                let v = f32::from_bits(raw);
                if !v.is_finite() || v <= 0.0 {
                    return Err(LoadError::ModPolicyOrBoundsViolation);
                }
                if role == BundleRole::Mod
                    && (((tag == LEN_TAG_DP || tag == LEN_TAG_PX) && !(8.0..=64.0).contains(&v))
                        || (tag == LEN_TAG_REM && !(0.5..=4.0).contains(&v)))
                {
                    return Err(LoadError::ModPolicyOrBoundsViolation);
                }
            }
        }
        if (pm & (1 << 2)) != 0 && !(1..=1000).contains(&font_weight) {
            return Err(LoadError::ModPolicyOrBoundsViolation);
        }
        if (pm & (1 << 3)) != 0 {
            let lh = f32::from_bits(s[1][2]);
            if !lh.is_finite()
                || lh <= 0.0
                || (role == BundleRole::Mod && !(0.8..=3.0).contains(&lh))
            {
                return Err(LoadError::ModPolicyOrBoundsViolation);
            }
        }

        let mut letter_spacing_parts = (s[2][0], s[2][1]);
        if (pm & (1 << 6)) != 0 {
            let (tag, raw) = letter_spacing_parts;
            if !is_valid_non_percent_len_tag(tag)
                || (role == BundleRole::Mod && is_viewport_len_tag(tag))
            {
                return Err(LoadError::ModPolicyOrBoundsViolation);
            }
            if tag == LEN_TAG_STATIC_CALC {
                let (has_pct, has_vp) = (raw < local_calc_len)
                    .then(|| calc_flags_of(raw))
                    .flatten()
                    .ok_or(LoadError::ModPolicyOrBoundsViolation)?;
                if has_pct || (role == BundleRole::Mod && has_vp) {
                    return Err(LoadError::ModPolicyOrBoundsViolation);
                }
                let global_calc = reloc
                    .calc_base
                    .checked_add(raw)
                    .filter(|&v| v <= CALC_POOL_INDEX_MASK)
                    .ok_or(LoadError::QuotaExceededFailClosed)?;
                letter_spacing_parts = (tag, global_calc);
            } else {
                let v = f32::from_bits(raw);
                if !v.is_finite() {
                    return Err(LoadError::ModPolicyOrBoundsViolation);
                }
                if role == BundleRole::Mod
                    && (((tag == LEN_TAG_DP || tag == LEN_TAG_PX) && v.abs() > 8.0)
                        || (tag == LEN_TAG_REM && !(-0.1..=0.5).contains(&v)))
                {
                    return Err(LoadError::ModPolicyOrBoundsViolation);
                }
            }
        }
        if (pm & (1 << 7)) != 0 {
            locale_id =
                resolve_interned_locale(locale_id).ok_or(LoadError::InvalidHeaderOrDigest)?;
        }

        Ok(Self {
            present_mask: pm,
            font_family_id,
            font_weight,
            locale_id,
            font_style,
            font_numeric,
            overflow_wrap,
            font_size_parts,
            line_height_bits: s[1][2],
            letter_spacing_parts,
        })
    }
}
