/// Maximum static or dynamic calc pool index carried in a solver handle.
pub const CALC_POOL_INDEX_MASK: u32 = 0x07FF_FFFF;

const MAX_CALC_HANDLE: u32 = ((CALC_POOL_INDEX_MASK << 1) + 2) << 3;

/// Encodes a pool index and a `non_negative` clamp flag as a nonzero, eight-byte-aligned
/// internal solver handle. Only the low 27 bits of `index` are used. The result fits on 32-bit
/// and 64-bit targets.
pub(crate) const fn encode_calc_handle(index: u32, non_negative: bool) -> u32 {
    let tagged = ((index & CALC_POOL_INDEX_MASK) << 1) | (non_negative as u32);
    (tagged + 1) << 3
}

/// Decodes the `non_negative` flag and pool index from a valid internal calc handle.
pub(crate) const fn decode_calc_handle(bits: u32) -> Option<(bool, usize)> {
    if bits == 0 || bits > MAX_CALC_HANDLE || bits & 0b111 != 0 {
        return None;
    }
    let tagged = (bits >> 3) - 1;
    Some((tagged & 1 != 0, (tagged >> 1) as usize))
}

/// Returns zero for a non-finite value and preserves any finite value.
pub fn finite_or_zero(value: f32) -> f32 {
    if value.is_finite() { value } else { 0.0 }
}

/// Returns a finite non-negative value, replacing negative and non-finite values with zero.
pub fn finite_non_negative(value: f32) -> f32 {
    finite_or_zero(value).max(0.0)
}

/// Clamps in CSS min/preferred/max order. The minimum wins when the bounds cross.
/// NaN means zero for the minimum, the minimum for the preferred value, and no maximum.
pub fn css_clamp(min: f32, preferred: f32, max: f32) -> f32 {
    let min = if min.is_nan() { 0.0 } else { min };
    let max = if max.is_nan() { f32::INFINITY } else { max };
    if preferred.is_nan() {
        min
    } else {
        preferred.min(max).max(min)
    }
}

/// Resolves a finite non-negative border-box dimension from the solver's constraints.
/// A known dimension takes precedence. Available space already excludes the node's margins.
pub fn resolve_definite_border_box(
    known: Option<f32>,
    preferred: Option<f32>,
    available_border: f32,
    min: f32,
    max: f32,
) -> f32 {
    let resolved = known.filter(|value| value.is_finite()).unwrap_or_else(|| {
        let basis = preferred
            .filter(|value| value.is_finite())
            .unwrap_or(available_border);
        css_clamp(min, basis, max)
    });
    if resolved.is_finite() {
        resolved.max(0.0)
    } else {
        finite_non_negative(min)
    }
}

#[cfg(test)]
mod tests {
    use taffy::style::{CalcHandle, CompactLength};

    use super::{CALC_POOL_INDEX_MASK, decode_calc_handle, encode_calc_handle};

    #[test]
    fn calc_handle_round_trip_matches_taffy_alignment_contract() {
        for (index, non_negative, expected) in [
            (0, false, 8_u64),
            (0, true, 16),
            (1, false, 24),
            (CALC_POOL_INDEX_MASK, false, 0x7fff_fff8),
            (CALC_POOL_INDEX_MASK, true, 0x8000_0000),
        ] {
            let bits = encode_calc_handle(index, non_negative);
            assert_eq!(u64::from(bits), expected);
            assert_ne!(bits, 0);
            assert_eq!(bits & 7, 0);
            assert_eq!(usize::try_from(expected), Ok(bits as usize));

            let handle = CalcHandle::from_bits(u64::from(bits));
            let length = CompactLength::calc(handle);
            assert!(length.is_plain_calc());
            assert_eq!(length.calc_value(), handle);
            assert_eq!(
                u32::try_from(length.calc_value().to_bits())
                    .ok()
                    .and_then(decode_calc_handle),
                Some((non_negative, index as usize))
            );
        }
        for invalid in [0, 7, 9, 0x8000_0008, u32::MAX] {
            assert_eq!(decode_calc_handle(invalid), None);
        }
    }
}
