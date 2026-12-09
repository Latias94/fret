/// Maximum static or dynamic calc pool index carried in a solver handle.
pub const CALC_POOL_INDEX_MASK: u32 = 0x07FF_FFFF;

const MAX_CALC_HANDLE: u32 = ((CALC_POOL_INDEX_MASK << 1) + 2) << 3;

/// Encodes a pool index and a dynamic-slot bit as a nonzero, eight-byte-aligned handle.
/// Only the low 27 bits of `index` are used. The result fits on 32-bit and 64-bit targets.
pub const fn encode_calc_handle(index: u32, dynamic: bool) -> u32 {
    let tagged = ((index & CALC_POOL_INDEX_MASK) << 1) | (dynamic as u32);
    (tagged + 1) << 3
}

/// Decodes the dynamic-slot bit and pool index from a valid Route Ω calc handle.
pub const fn decode_calc_handle(bits: u32) -> Option<(bool, usize)> {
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
