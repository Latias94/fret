use fret_core::runtime::StrRef;
use fret_loader::{
    BundleRole, LEN_TAG_DP, LEN_TAG_PX, LEN_TAG_REM, LEN_TAG_VMAX, LEN_TAG_VW, LoadError,
    MountProfile, SafeBytes, TY_ANGLE_ID, TY_ASSET_CUE_ID, TY_ASSET_CURSOR_ID, TY_ASSET_FONT_ID,
    TY_ASSET_ICON_ID, TY_ASSET_IMAGE_ID, TY_BOOL_ID, TY_COLOR_ID, TY_DURATION_ID, TY_INT_ID,
    TY_LENGTH_ID, TY_NULL_BASE_ID, TY_NULL_LITERAL, TY_NUMBER_ID, TY_RATIO_ID, TY_RATIO_SCALE_ID,
    TY_SIZE_SPEC_ID, TY_STRING_ID, TY_TRACK_SIZE_ID, TY_U64_ID,
};

use super::{BOUNDS, INVALID, take, types::base};

const DAG_ERROR: LoadError = LoadError::InvalidExprDagTopology;
const CONSTANT_WIDTH: usize = 24;
const SOURCE_WIDTH: usize = 8;

/// A typed constant read from a bundle's symbol pool.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Constant {
    /// Exact ABI type ID of the constant.
    pub ty: u16,
    /// Encoded value for this type.
    pub value: ConstantValue,
}

/// Value representations used by the ABI v1 constant table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ConstantValue {
    /// Scalar bits, interpreted using the constant's type ID.
    Bits(u64),
    /// UTF-8 in the bundle's read-only text buffer.
    String(StrRef),
    /// Premultiplied linear RGBA as four `f32` bit patterns.
    Color([u32; 4]),
}

pub(super) struct SymbolPool {
    strings_end: usize,
    text_end: usize,
    locales_end: usize,
    constants_end: usize,
    directory_end: usize,
    string_constants: Vec<u32>,
}

impl SymbolPool {
    pub(super) fn decode(section: &[u8], count: u32) -> Result<Self, LoadError> {
        let mut remaining = section;
        let header = SafeBytes(take(&mut remaining, 1, 32).ok_or(INVALID)?);
        if header.u32_le(0) != Some(count) || !header.is_all_zero(24, 32) {
            return Err(INVALID);
        }
        let n = |offset| {
            header
                .u32_le(offset)
                .map(|value| value as usize)
                .ok_or(INVALID)
        };
        let strings = take(&mut remaining, count as usize, 8).ok_or(INVALID)?;
        let strings_end = section.len() - remaining.len();
        let text = take(&mut remaining, n(4)?, 1).ok_or(INVALID)?;
        let text_end = section.len() - remaining.len();
        let locale_count = n(8)?;
        if locale_count > usize::from(u16::MAX) + 1 {
            return Err(INVALID);
        }
        let locales = take(&mut remaining, locale_count, 4).ok_or(INVALID)?;
        let locales_end = section.len() - remaining.len();
        let constants = take(&mut remaining, n(12)?, CONSTANT_WIDTH).ok_or(INVALID)?;
        let constants_end = section.len() - remaining.len();
        let directory = take(&mut remaining, n(16)?, SOURCE_WIDTH).ok_or(INVALID)?;
        let directory_end = section.len() - remaining.len();
        let sources = n(20)?;
        take(&mut remaining, sources, SOURCE_WIDTH).ok_or(INVALID)?;
        if !remaining.is_empty() {
            return Err(INVALID);
        }

        let text = std::str::from_utf8(text).map_err(|_| INVALID)?;
        let mut cursor = 0;
        for raw in strings.as_chunks::<8>().0 {
            let r = SafeBytes(raw);
            let offset = r.u32_le(0).ok_or(INVALID)?;
            let len = r.u32_le(4).ok_or(INVALID)?;
            if offset as usize != cursor || StrRef::from_rom(offset, len).is_none() {
                return Err(INVALID);
            }
            cursor = cursor.checked_add(len as usize).ok_or(INVALID)?;
            if !text.is_char_boundary(cursor) {
                return Err(INVALID);
            }
        }
        if cursor != text.len() {
            return Err(INVALID);
        }

        let string_constants = constants
            .as_chunks::<CONSTANT_WIDTH>()
            .0
            .iter()
            .enumerate()
            .filter_map(|(index, row)| (row[2] == 1).then_some(index as u32))
            .collect();
        let pool = Self {
            strings_end,
            text_end,
            locales_end,
            constants_end,
            directory_end,
            string_constants,
        };
        let mut previous = "";
        for (index, &raw) in locales.as_chunks::<4>().0.iter().enumerate() {
            let locale = pool
                .string(section, u32::from_le_bytes(raw))
                .ok_or(INVALID)?;
            if (index == 0 && !locale.is_empty())
                || (index > 0 && (!valid_locale(locale) || locale <= previous))
            {
                return Err(INVALID);
            }
            previous = locale;
        }

        let mut cursor = 0usize;
        for raw in directory.as_chunks::<SOURCE_WIDTH>().0 {
            let r = SafeBytes(raw);
            let start = r.u32_le(0).ok_or(DAG_ERROR)? as usize;
            let count = r.u32_le(4).ok_or(DAG_ERROR)? as usize;
            if start != cursor || count > fret_loader::MAX_DAG_LEN {
                return Err(DAG_ERROR);
            }
            cursor = cursor.checked_add(count).ok_or(DAG_ERROR)?;
        }
        if cursor != sources {
            return Err(DAG_ERROR);
        }
        Ok(pool)
    }

    pub(super) fn str_ref(&self, section: &[u8], id: u32) -> Option<StrRef> {
        let record = record(section.get(32..self.strings_end)?, id, 8)?;
        StrRef::from_rom(record.u32_le(0)?, record.u32_le(4)?)
    }

    pub(super) fn text<'a>(&self, section: &'a [u8]) -> &'a [u8] {
        section
            .get(self.strings_end..self.text_end)
            .unwrap_or_default()
    }

    pub(super) fn string<'a>(&self, section: &'a [u8], id: u32) -> Option<&'a str> {
        let handle = self.str_ref(section, id)?;
        let bytes =
            SafeBytes(self.text(section)).slice(handle.byte_offset(), handle.len as usize)?;
        std::str::from_utf8(bytes).ok()
    }

    pub(super) fn locale_count(&self) -> usize {
        (self.locales_end - self.text_end) / 4
    }

    pub(super) fn locale_id(&self, section: &[u8], id: u16) -> Option<u32> {
        let raw = section.get(self.text_end..self.locales_end)?;
        record(raw, u32::from(id), 4)?.u32_le(0)
    }

    pub(super) fn constant_count(&self) -> u32 {
        ((self.constants_end - self.locales_end) / CONSTANT_WIDTH) as u32
    }

    pub(super) fn constant_bytes<'a>(
        &self,
        section: &'a [u8],
    ) -> Option<&'a [[u8; CONSTANT_WIDTH]]> {
        Some(
            section
                .get(self.locales_end..self.constants_end)?
                .as_chunks()
                .0,
        )
    }

    pub(super) fn string_constants(&self) -> &[u32] {
        &self.string_constants
    }

    pub(super) fn same_sources(&self, section: &[u8], other: &Self, raw: &[u8]) -> bool {
        self.directory_end - self.constants_end == other.directory_end - other.constants_end
            && section
                .get(self.constants_end..)
                .is_some_and(|sources| raw.get(other.constants_end..) == Some(sources))
    }

    pub(super) fn symbol_prefix<'a>(
        &self,
        section: &'a [u8],
        count: u32,
    ) -> Option<(&'a [u8], &'a [u8])> {
        let size = (count as usize).checked_mul(8)?;
        let entries = section.get(32..self.strings_end)?.get(..size)?;
        let end = if count == 0 {
            0
        } else {
            let last = self.str_ref(section, count - 1)?;
            last.byte_offset().checked_add(last.len as usize)?
        };
        Some((entries, self.text(section).get(..end)?))
    }

    pub(super) fn string_count(&self) -> u32 {
        ((self.strings_end - 32) / 8) as u32
    }

    pub(super) fn constant(&self, section: &[u8], id: u32) -> Option<Constant> {
        let raw = section.get(self.locales_end..self.constants_end)?;
        self.decode_constant(section, record(raw, id, CONSTANT_WIDTH)?)
    }

    pub(super) fn verify_constants(
        &self,
        section: &[u8],
        role: BundleRole,
        profile: &MountProfile,
        asset_kind: impl Fn(u32) -> Option<u8>,
    ) -> Result<bool, LoadError> {
        let raw = section
            .get(self.locales_end..self.constants_end)
            .ok_or(INVALID)?;
        let mut hdr = false;
        for bytes in raw.as_chunks::<CONSTANT_WIDTH>().0 {
            let r = SafeBytes(bytes);
            if !r.is_all_zero(3, 8) {
                return Err(DAG_ERROR);
            }
            let constant = self.decode_constant(section, r).ok_or(DAG_ERROR)?;
            match constant.value {
                ConstantValue::Bits(bits) if r.is_all_zero(16, 24) => {
                    verify_scalar(constant.ty, bits, role, &asset_kind)?;
                }
                ConstantValue::String(_)
                    if base(constant.ty) == TY_STRING_ID && r.is_all_zero(12, 24) => {}
                ConstantValue::Color(rgba) if constant.ty == TY_COLOR_ID => {
                    hdr |= super::verify_rgba(rgba.map(f32::from_bits), role, profile)?;
                }
                _ => return Err(DAG_ERROR),
            }
        }
        Ok(hdr)
    }

    fn decode_constant(&self, section: &[u8], r: SafeBytes<'_>) -> Option<Constant> {
        let ty = r.u16_le(0)?;
        let value = match r.u8_at(2)? {
            0 => ConstantValue::Bits(r.u64_le(8)?),
            1 => ConstantValue::String(self.str_ref(section, r.u32_le(8)?)?),
            2 => ConstantValue::Color([r.u32_le(8)?, r.u32_le(12)?, r.u32_le(16)?, r.u32_le(20)?]),
            _ => return None,
        };
        Some(Constant { ty, value })
    }

    pub(super) fn source_count(&self) -> usize {
        (self.directory_end - self.constants_end) / SOURCE_WIDTH
    }

    pub(super) fn source_tape<'a>(&self, section: &'a [u8], dag: u32) -> Option<&'a [[u8; 8]]> {
        let directory = section.get(self.constants_end..self.directory_end)?;
        let span = record(directory, dag, SOURCE_WIDTH)?;
        let offset = (span.u32_le(0)? as usize).checked_mul(SOURCE_WIDTH)?;
        let len = (span.u32_le(4)? as usize).checked_mul(SOURCE_WIDTH)?;
        let table = SafeBytes(section.get(self.directory_end..)?).slice(offset, len)?;
        Some(table.as_chunks::<SOURCE_WIDTH>().0)
    }
}

fn record(bytes: &[u8], id: u32, width: usize) -> Option<SafeBytes<'_>> {
    let offset = (id as usize).checked_mul(width)?;
    SafeBytes(bytes).slice(offset, width).map(SafeBytes)
}

pub(super) fn valid_locale(locale: &str) -> bool {
    let mut parts = locale.split('-');
    parts.next().is_some_and(|part| {
        (2..=8).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_alphabetic())
    }) && parts.all(|part| {
        (1..=8).contains(&part.len()) && part.bytes().all(|byte| byte.is_ascii_alphanumeric())
    })
}

pub(super) fn verify_literal_length(
    tag: u32,
    bits: u32,
    allow_sizing: bool,
    role: BundleRole,
) -> Result<(), LoadError> {
    let valid = match tag {
        0 | 1 | 7 | 8 if allow_sizing => bits == 0,
        2 if allow_sizing => f32::from_bits(bits).is_finite(),
        LEN_TAG_PX | LEN_TAG_DP | LEN_TAG_REM | 6 => f32::from_bits(bits).is_finite(),
        LEN_TAG_VW..=LEN_TAG_VMAX => role == BundleRole::App && f32::from_bits(bits).is_finite(),
        _ => false,
    };
    if valid { Ok(()) } else { Err(BOUNDS) }
}

fn verify_scalar(
    ty: u16,
    bits: u64,
    role: BundleRole,
    asset_kind: impl Fn(u32) -> Option<u8>,
) -> Result<(), LoadError> {
    let valid = match base(ty) {
        TY_BOOL_ID => bits <= 1,
        TY_NULL_BASE_ID => ty == TY_NULL_LITERAL && bits == 0,
        TY_RATIO_ID => (0.0..=1.0).contains(&f64::from_bits(bits)),
        TY_NUMBER_ID | TY_RATIO_SCALE_ID | TY_ANGLE_ID | TY_DURATION_ID => {
            f64::from_bits(bits).is_finite()
        }
        TY_LENGTH_ID | TY_SIZE_SPEC_ID | TY_TRACK_SIZE_ID => {
            return verify_literal_length(
                (bits >> 32) as u32,
                bits as u32,
                base(ty) != TY_LENGTH_ID,
                role,
            );
        }
        TY_INT_ID | TY_U64_ID => true,
        asset_ty => {
            let kind = match asset_ty {
                TY_ASSET_ICON_ID => 1,
                TY_ASSET_IMAGE_ID => 2,
                TY_ASSET_CUE_ID => 3,
                TY_ASSET_FONT_ID => 4,
                TY_ASSET_CURSOR_ID => 5,
                _ => return Err(DAG_ERROR),
            };
            u32::try_from(bits).ok().and_then(asset_kind) == Some(kind)
        }
    };
    if valid { Ok(()) } else { Err(DAG_ERROR) }
}
