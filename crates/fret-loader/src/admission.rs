use crate::container::{BundleRole, STATIC_ADMISSION_LEN};
use crate::error::{LoadError, SafeBytes};

/// 12-pool watermark relocation bases (including `type_base: u16` to avoid `0x04 TypeTable` collisions across bundles).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PoolRelocationBase {
    pub static_ink_base: u32,
    pub static_grad_base: u32,
    pub bg_image_base: u32,
    pub text_metrics_base: u32,
    pub sizing_clamp_base: u32,
    pub calc_base: u32,
    pub skin_lut_base: u32,
    pub keyframe_base: u32,
    pub dag_base: u32,
    pub font_base: u32,
    pub asset_base: u32,
    pub type_base: u16,
}

/// Host admission budgets and security policies for loading `App` and `Mod` bundles (`§4.1`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MountProfile {
    pub max_app_bundle_bytes: u32,
    pub max_mod_bundle_bytes: u32,
    pub max_mod_pak_bytes: u64,
    pub max_texture_dimension: u32,
    pub require_ed25519_signature: bool,
    pub verify_optional_signature: bool,
    pub allow_mod_hdr_headroom: bool,
    pub max_mod_offscreen_layers: u16,
    pub max_mod_blur_radius_dp: f32,
    pub max_mod_dynamic_ink_slots: u16,
    pub max_mod_dynamic_gradient_slots: u16,
    pub max_mod_dynamic_clamp_calc_slots: u16,
    pub max_mod_total_anim_tracks: u16,
    pub max_mod_font_atlas_bytes: u32,
    pub max_mod_texture_atlas_bytes: u32,
    pub min_mod_cue_interval_ms: u16,
}

impl Default for MountProfile {
    fn default() -> Self {
        Self {
            max_app_bundle_bytes: 32 * 1024 * 1024,
            max_mod_bundle_bytes: 4 * 1024 * 1024,
            max_mod_pak_bytes: 64 * 1024 * 1024,
            max_texture_dimension: 4096,
            require_ed25519_signature: false,
            verify_optional_signature: true,
            allow_mod_hdr_headroom: false,
            max_mod_offscreen_layers: 4,
            max_mod_blur_radius_dp: 64.0,
            max_mod_dynamic_ink_slots: 64,
            max_mod_dynamic_gradient_slots: 16,
            max_mod_dynamic_clamp_calc_slots: 32,
            max_mod_total_anim_tracks: 32,
            max_mod_font_atlas_bytes: 8 * 1024 * 1024,
            max_mod_texture_atlas_bytes: 16 * 1024 * 1024,
            min_mod_cue_interval_ms: 80,
        }
    }
}

/// Decoded `0x01 StaticAdmission` 48 B resource/version header (`§3.7`).
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct StaticAdmissionSummary {
    pub offscreen_layers: u16,
    pub dynamic_ink_slots: u16,
    pub dynamic_gradient_slots: u16,
    pub dynamic_clamp_calc_slots: u16,
    pub concurrent_anim_tracks: u16,
    pub max_blur_radius_dp: f32,
    pub font_atlas_bytes: u32,
    pub texture_atlas_bytes: u32,
    pub pkg_semver: [u16; 3],
    pub target_min_semver: [u16; 3],
    pub target_max_excl_semver: [u16; 3],
    pub has_target_range: bool,
}

impl StaticAdmissionSummary {
    /// Decodes and validates the exact 48 B `0x01 StaticAdmission` section.
    pub fn decode_48b(sec: &[u8], role: BundleRole) -> Result<Self, LoadError> {
        if sec.len() != STATIC_ADMISSION_LEN {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
        let r = SafeBytes(sec);
        let reserved_u16 = r.u16_le(10).ok_or(LoadError::InvalidHeaderOrDigest)?;
        let semver_flags = r.u16_le(42).ok_or(LoadError::InvalidHeaderOrDigest)?;
        let reserved_u32 = r.u32_le(44).ok_or(LoadError::InvalidHeaderOrDigest)?;
        if reserved_u16 != 0 || (semver_flags & !1) != 0 || reserved_u32 != 0 {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
        let has_target_range = (semver_flags & 1) != 0;
        if (role == BundleRole::Mod && !has_target_range)
            || (role == BundleRole::App && has_target_range)
        {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
        let read_semver = |off: usize| -> Option<[u16; 3]> {
            Some([r.u16_le(off)?, r.u16_le(off + 2)?, r.u16_le(off + 4)?])
        };
        let target_min_semver = read_semver(30).ok_or(LoadError::InvalidHeaderOrDigest)?;
        let target_max_excl_semver = read_semver(36).ok_or(LoadError::InvalidHeaderOrDigest)?;
        if has_target_range {
            if target_min_semver >= target_max_excl_semver {
                return Err(LoadError::InvalidHeaderOrDigest);
            }
        } else if target_min_semver != [0; 3] || target_max_excl_semver != [0; 3] {
            return Err(LoadError::InvalidHeaderOrDigest);
        }
        Ok(Self {
            offscreen_layers: r.u16_le(0).ok_or(LoadError::InvalidHeaderOrDigest)?,
            dynamic_ink_slots: r.u16_le(2).ok_or(LoadError::InvalidHeaderOrDigest)?,
            dynamic_gradient_slots: r.u16_le(4).ok_or(LoadError::InvalidHeaderOrDigest)?,
            dynamic_clamp_calc_slots: r.u16_le(6).ok_or(LoadError::InvalidHeaderOrDigest)?,
            concurrent_anim_tracks: r.u16_le(8).ok_or(LoadError::InvalidHeaderOrDigest)?,
            max_blur_radius_dp: r.f32_le(12).ok_or(LoadError::InvalidHeaderOrDigest)?,
            font_atlas_bytes: r.u32_le(16).ok_or(LoadError::InvalidHeaderOrDigest)?,
            texture_atlas_bytes: r.u32_le(20).ok_or(LoadError::InvalidHeaderOrDigest)?,
            pkg_semver: read_semver(24).ok_or(LoadError::InvalidHeaderOrDigest)?,
            target_min_semver,
            target_max_excl_semver,
            has_target_range,
        })
    }
}

/// Validates Mod binary SemVer compatibility, declared vs. derived bounds, and cumulative `MountProfile` quotas.
pub fn check_mod_admission_and_semver(
    host_semver: [u16; 3],
    already_used: &StaticAdmissionSummary,
    declared: &StaticAdmissionSummary,
    derived_min: &StaticAdmissionSummary,
    profile: &MountProfile,
) -> Result<StaticAdmissionSummary, LoadError> {
    if !declared.has_target_range
        || host_semver < declared.target_min_semver
        || host_semver >= declared.target_max_excl_semver
    {
        return Err(LoadError::BindingOrVersionMismatch);
    }
    if !declared.max_blur_radius_dp.is_finite()
        || !derived_min.max_blur_radius_dp.is_finite()
        || !profile.max_mod_blur_radius_dp.is_finite()
        || profile.max_mod_blur_radius_dp < 0.0
        || declared.max_blur_radius_dp < 0.0
        || declared.max_blur_radius_dp < derived_min.max_blur_radius_dp
        || declared.offscreen_layers < derived_min.offscreen_layers
        || declared.dynamic_ink_slots < derived_min.dynamic_ink_slots
        || declared.dynamic_gradient_slots < derived_min.dynamic_gradient_slots
        || declared.dynamic_clamp_calc_slots < derived_min.dynamic_clamp_calc_slots
        || declared.concurrent_anim_tracks < derived_min.concurrent_anim_tracks
        || declared.font_atlas_bytes < derived_min.font_atlas_bytes
        || declared.texture_atlas_bytes < derived_min.texture_atlas_bytes
        || declared.max_blur_radius_dp > profile.max_mod_blur_radius_dp.min(64.0)
    {
        return Err(LoadError::ModPolicyOrBoundsViolation);
    }

    let offscreen_layers = already_used
        .offscreen_layers
        .checked_add(declared.offscreen_layers)
        .filter(|&v| v <= profile.max_mod_offscreen_layers)
        .ok_or(LoadError::QuotaExceededFailClosed)?;
    let dynamic_ink_slots = already_used
        .dynamic_ink_slots
        .checked_add(declared.dynamic_ink_slots)
        .filter(|&v| v <= profile.max_mod_dynamic_ink_slots)
        .ok_or(LoadError::QuotaExceededFailClosed)?;
    let dynamic_gradient_slots = already_used
        .dynamic_gradient_slots
        .checked_add(declared.dynamic_gradient_slots)
        .filter(|&v| v <= profile.max_mod_dynamic_gradient_slots)
        .ok_or(LoadError::QuotaExceededFailClosed)?;
    let dynamic_clamp_calc_slots = already_used
        .dynamic_clamp_calc_slots
        .checked_add(declared.dynamic_clamp_calc_slots)
        .filter(|&v| v <= profile.max_mod_dynamic_clamp_calc_slots)
        .ok_or(LoadError::QuotaExceededFailClosed)?;
    let concurrent_anim_tracks = already_used
        .concurrent_anim_tracks
        .checked_add(declared.concurrent_anim_tracks)
        .filter(|&v| v <= profile.max_mod_total_anim_tracks)
        .ok_or(LoadError::QuotaExceededFailClosed)?;
    let font_atlas_bytes = already_used
        .font_atlas_bytes
        .checked_add(declared.font_atlas_bytes)
        .filter(|&v| v <= profile.max_mod_font_atlas_bytes)
        .ok_or(LoadError::QuotaExceededFailClosed)?;
    let texture_atlas_bytes = already_used
        .texture_atlas_bytes
        .checked_add(declared.texture_atlas_bytes)
        .filter(|&v| v <= profile.max_mod_texture_atlas_bytes)
        .ok_or(LoadError::QuotaExceededFailClosed)?;

    Ok(StaticAdmissionSummary {
        offscreen_layers,
        dynamic_ink_slots,
        dynamic_gradient_slots,
        dynamic_clamp_calc_slots,
        concurrent_anim_tracks,
        max_blur_radius_dp: already_used
            .max_blur_radius_dp
            .max(declared.max_blur_radius_dp),
        font_atlas_bytes,
        texture_atlas_bytes,
        ..StaticAdmissionSummary::default()
    })
}

/// Mod motion timing verification (required on `0x09` and `0x0E`):
/// blocks strobe (`iterations > 16.0`), zero-duration spin, infinite loops, `reduced_motion: .keep`, and zombie exit-snapshot DoS.
#[inline]
pub fn verify_mod_motion_timing(
    duration_ms: f32,
    delay_ms: f32,
    iterations: f32,
    is_exit_phase: bool,
    is_infinite: bool,
    reduced_motion_keep: bool,
) -> Result<(), LoadError> {
    if is_infinite
        || reduced_motion_keep
        || !duration_ms.is_finite()
        || !delay_ms.is_finite()
        || !iterations.is_finite()
        || duration_ms < 0.0
        || delay_ms < 0.0
        || !(0.0..=16.0).contains(&iterations)
        || (duration_ms == 0.0 && iterations > 1.0)
    {
        return Err(LoadError::ModPolicyOrBoundsViolation);
    }
    let total = delay_ms + duration_ms * iterations;
    let cap = if is_exit_phase { 500.0 } else { 2000.0 };
    if !total.is_finite() || total > cap {
        return Err(LoadError::ModPolicyOrBoundsViolation);
    }
    Ok(())
}
