use crate::admission::PoolRelocationBase;
use crate::container::BundleRole;
use crate::error::{LoadError, SafeBytes};

/// Frozen built-in primitive `TypeId(0..=21)` table, nominal `TypeTable` verification, and total `taint_of_type_id`.
/// Every `Secret<U>` encodes as an explicit `SecretWrap` entry in `0x04 TypeTable` (`inherent = TAINT_OUTER_SECRET`).
pub const NULLABLE_TYPE_BIT: u16 = 0x8000;
pub const TY_BOOL_ID: u16 = 0;
pub const TY_INT_ID: u16 = 1;
pub const TY_U64_ID: u16 = 2;
pub const TY_NUMBER_ID: u16 = 3;
pub const TY_RATIO_ID: u16 = 4;
pub const TY_RATIO_SCALE_ID: u16 = 5;
pub const TY_LENGTH_ID: u16 = 6;
pub const TY_ANGLE_ID: u16 = 7;
pub const TY_DURATION_ID: u16 = 8;
pub const TY_COLOR_ID: u16 = 9;
pub const TY_GRADIENT_ID: u16 = 10;
pub const TY_STRING_ID: u16 = 11;
pub const TY_RICH_SPAN_ID: u16 = 12;
pub const TY_RICH_TEXT_ID: u16 = 13;
pub const TY_ASSET_ICON_ID: u16 = 14;
pub const TY_NULL_BASE_ID: u16 = 15;
pub const TY_ASSET_IMAGE_ID: u16 = 16;
pub const TY_ASSET_CUE_ID: u16 = 17;
pub const TY_ASSET_FONT_ID: u16 = 18;
pub const TY_ASSET_CURSOR_ID: u16 = 19;
pub const TY_SIZE_SPEC_ID: u16 = 20;
pub const TY_TRACK_SIZE_ID: u16 = 21;
pub const BUILTIN_TYPE_LIMIT: u16 = 22;
pub const TY_NULL_LITERAL: u16 = NULLABLE_TYPE_BIT | TY_NULL_BASE_ID;
pub const FIRST_NOMINAL_TYPE_ID: u16 = 32;

pub const TAINT_PUBLIC: u8 = 0b00;
pub const TAINT_CONTAINS_SECRET: u8 = 0b01;
pub const TAINT_OUTER_SECRET: u8 = 0b10;

pub const SLOT_TYPE_TAG_DISCRETE_ENUM: u8 = 11;
pub const IMPORTED_TOKEN_SLOT_DESC_LEN: usize = 24;

/// Hashes a unit enum's nominal name and ordered variant names for the token ABI.
pub fn discrete_enum_abi_hash<'a>(
    name: &str,
    variants: impl Iterator<Item = &'a str> + Clone,
) -> Option<u64> {
    use crate::blake3::Blake3Hasher;

    let mut hasher = Blake3Hasher::new();
    let write_name = |hasher: &mut Blake3Hasher, name: &str| -> Option<()> {
        if name.is_empty() {
            return None;
        }
        hasher.update(&u32::try_from(name.len()).ok()?.to_le_bytes());
        hasher.update(name.as_bytes());
        Some(())
    };
    let count = u16::try_from(variants.clone().count()).ok()?;
    if count == 0 {
        return None;
    }
    hasher.update(&[0, 0xfe, NominalTypeKind::Enum as u8]);
    write_name(&mut hasher, name)?;
    hasher.update(&u32::from(count).to_le_bytes());
    for variant in variants {
        write_name(&mut hasher, variant)?;
        hasher.update(&[1]);
    }
    for _ in 0..count {
        // Unit variants use a non-null Bool lane in the nominal type table.
        hasher.update(&[0, 0, 0]);
    }
    let [a, b, c, d, e, f, g, h, ..] = hasher.finalize();
    Some(u64::from_le_bytes([a, b, c, d, e, f, g, h]))
}

#[inline]
pub const fn is_valid_builtin_base(base_ty: u16) -> bool {
    base_ty < BUILTIN_TYPE_LIMIT && base_ty != TY_NULL_BASE_ID
}

#[inline]
pub const fn builtin_coarse_ty(base_ty: u16) -> Option<u8> {
    match base_ty {
        TY_BOOL_ID => Some(0),
        TY_INT_ID | TY_U64_ID => Some(1),
        TY_NUMBER_ID => Some(2),
        TY_RATIO_ID | TY_RATIO_SCALE_ID => Some(3),
        TY_LENGTH_ID | TY_SIZE_SPEC_ID | TY_TRACK_SIZE_ID => Some(4),
        TY_ANGLE_ID => Some(5),
        TY_DURATION_ID => Some(6),
        TY_COLOR_ID => Some(7),
        TY_GRADIENT_ID => Some(8),
        TY_STRING_ID => Some(9),
        TY_ASSET_ICON_ID | TY_ASSET_IMAGE_ID | TY_ASSET_CUE_ID | TY_ASSET_FONT_ID
        | TY_ASSET_CURSOR_ID => Some(10),
        TY_RICH_SPAN_ID => Some(12),
        TY_RICH_TEXT_ID => Some(13),
        TY_NULL_BASE_ID => Some(15),
        _ => None,
    }
}

#[inline]
pub const fn join_taint(a: u8, b: u8) -> u8 {
    if ((a | b) & TAINT_OUTER_SECRET) != 0 {
        TAINT_OUTER_SECRET
    } else if ((a | b) & TAINT_CONTAINS_SECRET) != 0 {
        TAINT_CONTAINS_SECRET
    } else {
        TAINT_PUBLIC
    }
}

/// Total taint function for any `TypeId(u16)` (`§3.6`).
#[inline]
pub fn taint_of_type_id(
    ty_id: u16,
    nominal_inherent_taint_of: &impl Fn(u16) -> Option<u8>,
) -> Option<u8> {
    if ty_id == TY_NULL_LITERAL {
        return Some(TAINT_PUBLIC);
    }
    let base_ty = ty_id & !NULLABLE_TYPE_BIT;
    let base_taint = if base_ty < FIRST_NOMINAL_TYPE_ID {
        if !is_valid_builtin_base(base_ty) {
            return None;
        }
        TAINT_PUBLIC
    } else {
        nominal_inherent_taint_of(base_ty).filter(|&t| t <= TAINT_OUTER_SECRET)?
    };
    if (ty_id & NULLABLE_TYPE_BIT) != 0 {
        Some(if base_taint == TAINT_PUBLIC {
            TAINT_PUBLIC
        } else {
            TAINT_CONTAINS_SECRET
        })
    } else {
        Some(base_taint)
    }
}

/// `0x04 TypeTable` nominal type kind.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum NominalTypeKind {
    Struct = 0,
    Tuple = 1,
    Enum = 2,
    List = 3,
    SecretWrap = 4,
}

impl NominalTypeKind {
    #[inline]
    pub const fn from_u8(raw: u8) -> Option<Self> {
        match raw {
            0 => Some(Self::Struct),
            1 => Some(Self::Tuple),
            2 => Some(Self::Enum),
            3 => Some(Self::List),
            4 => Some(Self::SecretWrap),
            _ => None,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NominalTypeHeader {
    pub kind: NominalTypeKind,
    pub declared_taint: u8,
    pub child_offset: u32,
    pub child_count: u16,
}

/// `0x04 TypeTable` non-recursive single-pass verification:
/// 1. `Struct`/`Tuple`/`Enum`/`SecretWrap` enforce strict backward refs `child_base < self_id` (eliminates value-type cycles and nested `SecretWrap`).
/// 2. Only boxed `List` permits forward refs `elem_base < total_types` (with `elem_base != self_id`), supporting recursive trees like `SceneNode`.
/// 3. Single-pass check that each `declared_taint` equals the fixed-point disjunction of children, zero recursion and sound against taint under-reporting.
pub fn verify_type_table(
    headers: &[NominalTypeHeader],
    children: &[u16],
    role: BundleRole,
) -> Result<(), LoadError> {
    let total_nominal = headers.len();
    let max_nominal = (NULLABLE_TYPE_BIT as usize) - (FIRST_NOMINAL_TYPE_ID as usize);
    if total_nominal > max_nominal {
        return Err(LoadError::QuotaExceededFailClosed);
    }

    let mut cursor: usize = 0;
    for (k, h) in headers.iter().enumerate() {
        let self_id = FIRST_NOMINAL_TYPE_ID + (k as u16);
        let off = h.child_offset as usize;
        let cnt = h.child_count as usize;
        if off != cursor {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
        let end = off
            .checked_add(cnt)
            .ok_or(LoadError::InvalidHeaderOrDigest)?;
        let kids = children
            .get(off..end)
            .ok_or(LoadError::InvalidHeaderOrDigest)?;
        cursor = end;

        if role == BundleRole::Mod
            && (h.kind == NominalTypeKind::SecretWrap || h.declared_taint != TAINT_PUBLIC)
        {
            return Err(LoadError::ModForbiddenBinarySection);
        }

        match h.kind {
            NominalTypeKind::SecretWrap => {
                let Some(&inner) = kids.first() else {
                    return Err(LoadError::InvalidHeaderOrDigest);
                };
                if kids.len() != 1 || h.declared_taint != TAINT_OUTER_SECRET {
                    return Err(LoadError::InvalidHeaderOrDigest);
                }
                if inner == TY_NULL_LITERAL {
                    return Err(LoadError::InvalidHeaderOrDigest);
                }
                let inner_base = inner & !NULLABLE_TYPE_BIT;
                if inner_base < FIRST_NOMINAL_TYPE_ID {
                    if !is_valid_builtin_base(inner_base) {
                        return Err(LoadError::InvalidHeaderOrDigest);
                    }
                } else {
                    if inner_base >= self_id {
                        return Err(LoadError::InvalidHeaderOrDigest);
                    }
                    let target = headers
                        .get((inner_base - FIRST_NOMINAL_TYPE_ID) as usize)
                        .ok_or(LoadError::InvalidHeaderOrDigest)?;
                    // Statically forbids nested Secret<Secret<U>> and Secret<Secret<U>?> (E506)
                    if target.kind == NominalTypeKind::SecretWrap {
                        return Err(LoadError::InvalidHeaderOrDigest);
                    }
                }
            }
            NominalTypeKind::Struct | NominalTypeKind::Tuple | NominalTypeKind::Enum => {
                if h.declared_taint > TAINT_CONTAINS_SECRET {
                    return Err(LoadError::InvalidHeaderOrDigest);
                }
                let mut any_secret = false;
                for &c in kids {
                    if c == TY_NULL_LITERAL {
                        return Err(LoadError::InvalidHeaderOrDigest);
                    }
                    let c_base = c & !NULLABLE_TYPE_BIT;
                    if c_base < FIRST_NOMINAL_TYPE_ID {
                        if !is_valid_builtin_base(c_base) {
                            return Err(LoadError::InvalidHeaderOrDigest);
                        }
                    } else {
                        if c_base >= self_id {
                            return Err(LoadError::InvalidHeaderOrDigest);
                        }
                        let target = headers
                            .get((c_base - FIRST_NOMINAL_TYPE_ID) as usize)
                            .ok_or(LoadError::InvalidHeaderOrDigest)?;
                        if target.declared_taint != TAINT_PUBLIC {
                            any_secret = true;
                        }
                    }
                }
                let expected = if any_secret {
                    TAINT_CONTAINS_SECRET
                } else {
                    TAINT_PUBLIC
                };
                if h.declared_taint != expected {
                    return Err(LoadError::InvalidHeaderOrDigest);
                }
            }
            NominalTypeKind::List => {
                let Some(&elem) = kids.first() else {
                    return Err(LoadError::InvalidHeaderOrDigest);
                };
                if kids.len() != 1 || h.declared_taint > TAINT_CONTAINS_SECRET {
                    return Err(LoadError::InvalidHeaderOrDigest);
                }
                if elem == TY_NULL_LITERAL {
                    return Err(LoadError::InvalidHeaderOrDigest);
                }
                let elem_base = elem & !NULLABLE_TYPE_BIT;
                let elem_taint = if elem_base < FIRST_NOMINAL_TYPE_ID {
                    if !is_valid_builtin_base(elem_base) {
                        return Err(LoadError::InvalidHeaderOrDigest);
                    }
                    TAINT_PUBLIC
                } else {
                    let idx = (elem_base - FIRST_NOMINAL_TYPE_ID) as usize;
                    if idx >= total_nominal || elem_base == self_id {
                        return Err(LoadError::InvalidHeaderOrDigest);
                    }
                    let t = headers
                        .get(idx)
                        .ok_or(LoadError::InvalidHeaderOrDigest)?
                        .declared_taint;
                    if t > TAINT_OUTER_SECRET {
                        return Err(LoadError::InvalidHeaderOrDigest);
                    }
                    t
                };
                let expected = if elem_taint != TAINT_PUBLIC {
                    TAINT_CONTAINS_SECRET
                } else {
                    TAINT_PUBLIC
                };
                if h.declared_taint != expected {
                    return Err(LoadError::InvalidHeaderOrDigest);
                }
            }
        }
    }
    if cursor != children.len() {
        return Err(LoadError::InvalidHeaderOrDigest);
    }
    Ok(())
}

/// Relocates a bundle-local `TypeId` by `PoolRelocationBase.type_base` without overflowing into `0x8000`.
#[inline]
pub fn relocate_type_id(
    local_ty: u16,
    local_nominal_count: u16,
    reloc: &PoolRelocationBase,
) -> Result<u16, LoadError> {
    if local_ty == TY_NULL_LITERAL {
        return Ok(TY_NULL_LITERAL);
    }
    let nullable = local_ty & NULLABLE_TYPE_BIT;
    let base = local_ty & !NULLABLE_TYPE_BIT;
    if base < FIRST_NOMINAL_TYPE_ID {
        if !is_valid_builtin_base(base) {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
        return Ok(local_ty);
    }
    let local_idx = base - FIRST_NOMINAL_TYPE_ID;
    if local_idx >= local_nominal_count {
        return Err(LoadError::InvalidHeaderOrDigest);
    }
    let global_base = base
        .checked_add(reloc.type_base)
        .filter(|&v| v < NULLABLE_TYPE_BIT)
        .ok_or(LoadError::QuotaExceededFailClosed)?;
    Ok(global_base | nullable)
}

/// `0x04 ImportedSchemas` sparse imported slot (`24 B` aligned).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImportedTokenSlotDesc {
    pub slot_path_hash: u64,
    pub type_abi_hash: u64,
    pub local_slot: u16,
    pub expected_type_tag: u8,
    pub flags: u8,
    pub local_type_id: u16,
    pub reserved: u16,
}

impl ImportedTokenSlotDesc {
    /// Decodes a 24-byte little-endian `ImportedTokenSlotDesc` entry.
    pub fn decode_24b(raw: &[u8]) -> Result<Self, LoadError> {
        if raw.len() != IMPORTED_TOKEN_SLOT_DESC_LEN {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
        let r = SafeBytes(raw);
        Ok(Self {
            slot_path_hash: r.u64_le(0).ok_or(LoadError::InvalidHeaderOrDigest)?,
            type_abi_hash: r.u64_le(8).ok_or(LoadError::InvalidHeaderOrDigest)?,
            local_slot: r.u16_le(16).ok_or(LoadError::InvalidHeaderOrDigest)?,
            expected_type_tag: r.u8_at(18).ok_or(LoadError::InvalidHeaderOrDigest)?,
            flags: r.u8_at(19).ok_or(LoadError::InvalidHeaderOrDigest)?,
            local_type_id: r.u16_le(20).ok_or(LoadError::InvalidHeaderOrDigest)?,
            reserved: r.u16_le(22).ok_or(LoadError::InvalidHeaderOrDigest)?,
        })
    }
}

/// Verifies a demand-imported token slot against host schema metadata and local enum ABI hash (`E612` on mismatch).
#[inline]
pub fn verify_imported_token_slot(
    imp: ImportedTokenSlotDesc,
    host_slot_type_tag: u8,
    host_type_abi_hash: u64,
    local_enum_abi_hash: impl Fn(u16) -> Option<u64>,
) -> Result<(), LoadError> {
    if imp.flags != 0 || imp.reserved != 0 || imp.expected_type_tag != host_slot_type_tag {
        return Err(LoadError::TokenAbiMismatch);
    }
    if imp.expected_type_tag == SLOT_TYPE_TAG_DISCRETE_ENUM {
        if imp.type_abi_hash == 0
            || imp.type_abi_hash != host_type_abi_hash
            || imp.local_type_id < FIRST_NOMINAL_TYPE_ID
            || (imp.local_type_id & NULLABLE_TYPE_BIT) != 0
            || local_enum_abi_hash(imp.local_type_id) != Some(host_type_abi_hash)
        {
            return Err(LoadError::TokenAbiMismatch);
        }
    } else if imp.type_abi_hash != 0
        || (imp.local_type_id & NULLABLE_TYPE_BIT) != 0
        || !is_valid_builtin_base(imp.local_type_id)
    {
        return Err(LoadError::TokenAbiMismatch);
    }
    Ok(())
}

/// Branch type join `(T, T) -> T`, `(T, Null) -> T?`, `(T, T?) -> T?`.
#[inline]
pub const fn merge_branch_types(ta: u16, tb: u16) -> Option<u16> {
    if ta == tb {
        return Some(ta);
    }
    if ta == TY_NULL_LITERAL && (tb & !NULLABLE_TYPE_BIT) != TY_NULL_BASE_ID {
        return Some(tb | NULLABLE_TYPE_BIT);
    }
    if tb == TY_NULL_LITERAL && (ta & !NULLABLE_TYPE_BIT) != TY_NULL_BASE_ID {
        return Some(ta | NULLABLE_TYPE_BIT);
    }
    if (ta & !NULLABLE_TYPE_BIT) == (tb & !NULLABLE_TYPE_BIT)
        && (ta & !NULLABLE_TYPE_BIT) != TY_NULL_BASE_ID
    {
        return Some(ta | tb);
    }
    None
}

/// Exact slot assignment match: requires exact equality, or for nullable slots `TY_NULL_LITERAL` / non-null base (blocks `SecretWrap` laundering).
#[inline]
pub const fn type_assignable_to_slot(val_ty: u16, slot_ty: u16) -> bool {
    if val_ty == slot_ty {
        return true;
    }
    if (slot_ty & NULLABLE_TYPE_BIT) != 0 {
        let slot_base = slot_ty & !NULLABLE_TYPE_BIT;
        if val_ty == TY_NULL_LITERAL || val_ty == slot_base {
            return true;
        }
    }
    false
}
