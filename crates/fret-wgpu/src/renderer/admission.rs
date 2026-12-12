use fret_render::{BlendMode, DrawCmd, DrawList};
use std::num::NonZeroU32;

use crate::atlas::{DEFAULT_MAX_EVICTIONS, GlyphAtlas, GlyphAtlasBudget};

use super::layers::PixelRegion;
use super::{
    BackdropState, Geometry, LayerState, PreparedPass, RenderError, WgpuUiRenderer, bucket_extent,
};

/// Per-preparation GPU work and glyph residency budget for one restricted mount.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct SandboxRenderQuota {
    /// Physical pixel samples processed by draws, offscreen writes, copies and filter taps.
    pub max_pixel_flux: u64,
    /// Total number of offscreen passes, including backdrop filtering and replay.
    pub max_offscreen_passes: u32,
    /// Number of backdrop reduction and filter passes.
    pub max_filter_passes: u32,
    /// Residency budget for the mount's glyph atlas.
    pub glyph_atlas: GlyphAtlasBudget,
    /// Maximum number of new glyph and icon rasters per preparation.
    pub max_new_glyphs_per_frame: NonZeroU32,
    /// Maximum number of glyph atlas pages evicted or recycled per preparation.
    pub max_glyph_evictions_per_frame: u32,
}

impl Default for SandboxRenderQuota {
    fn default() -> Self {
        Self {
            max_pixel_flux: 32 * 1024 * 1024,
            max_offscreen_passes: 12,
            max_filter_passes: 8,
            glyph_atlas: GlyphAtlasBudget {
                max_pages: 4,
                max_bytes: 4 * 1024 * 1024,
            },
            max_new_glyphs_per_frame: NonZeroU32::new(64).unwrap(),
            max_glyph_evictions_per_frame: 2,
        }
    }
}

#[derive(Debug)]
pub(super) struct SandboxPass {
    pub quota: SandboxRenderQuota,
    pub public: GlyphAtlas,
    pub private: Option<Box<GlyphAtlas>>,
}

impl SandboxPass {
    pub fn new(renderer: &WgpuUiRenderer, quota: SandboxRenderQuota) -> Self {
        let mut public = renderer.empty_glyph_atlas();
        public.set_budget(quota.glyph_atlas);
        public.max_new_glyphs = quota.max_new_glyphs_per_frame.get();
        public.max_page_extent = 512;
        public.append_pages = Some([None; 3]);
        Self {
            quota,
            public,
            private: None,
        }
    }
}

/// Per-pass limits for Fret-owned compositing attachments. The host owns quotas shared
/// across mounts, pass states, submissions and its own render targets.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct GpuAdmissionLimits {
    /// Number of visible isolated layers whose targets are retained for the pass.
    pub max_isolated_layers: u32,
    /// Maximum active isolated layer stack depth.
    pub max_nesting_depth: u32,
    /// Number of concurrently reserved backdrop captures and filters.
    pub max_backdrop_blurs: u32,
    /// Maximum effective blur radius in physical pixels, before filter downsampling.
    pub max_blur_radius: u32,
    /// Maximum active nonrectangular clip paths, including inherited clips.
    pub max_clip_paths: u32,
    /// Maximum total physical samples across Fret's offscreen attachments, in millions.
    pub max_offscreen_megapixels: u32,
    /// Maximum physical width or height of a Fret-owned compositing attachment.
    pub max_attachment_dimension: u32,
    /// Maximum physical samples in one compositing attachment, in millions.
    pub max_attachment_megapixels: u32,
    /// Maximum glyph page evictions or recycles across both atlases in one preparation.
    pub max_glyph_evictions_per_frame: u32,
}

impl Default for GpuAdmissionLimits {
    fn default() -> Self {
        Self {
            max_isolated_layers: 128,
            max_nesting_depth: 32,
            max_backdrop_blurs: 64,
            max_blur_radius: 512,
            max_clip_paths: 64,
            max_offscreen_megapixels: 64,
            max_attachment_dimension: 8192,
            max_attachment_megapixels: 24,
            max_glyph_evictions_per_frame: DEFAULT_MAX_EVICTIONS,
        }
    }
}

impl GpuAdmissionLimits {
    pub(super) fn glyph_evictions(self, sandbox: Option<SandboxRenderQuota>) -> u32 {
        self.max_glyph_evictions_per_frame
            .min(DEFAULT_MAX_EVICTIONS)
            .min(sandbox.map_or(DEFAULT_MAX_EVICTIONS, |quota| {
                quota.max_glyph_evictions_per_frame
            }))
    }
}

#[test]
fn tightening_the_global_or_sandbox_limit_never_increases_atlas_evictions() {
    for global in 0..=DEFAULT_MAX_EVICTIONS + 2 {
        for restricted in 0..=DEFAULT_MAX_EVICTIONS + 2 {
            let quota = SandboxRenderQuota {
                max_glyph_evictions_per_frame: restricted,
                ..Default::default()
            };
            let limits = GpuAdmissionLimits {
                max_glyph_evictions_per_frame: global,
                ..Default::default()
            };
            let actual = limits.glyph_evictions(Some(quota));
            assert_eq!(actual, global.min(restricted).min(DEFAULT_MAX_EVICTIONS));
            let tighter = GpuAdmissionLimits {
                max_glyph_evictions_per_frame: global.saturating_sub(1),
                ..limits
            };
            assert!(tighter.glyph_evictions(Some(quota)) <= actual);
            assert!(actual <= limits.glyph_evictions(None));
        }
    }
}

/// Resource named by a GPU admission rejection. Pixel budgets report physical samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum GpuAdmissionResource {
    /// Number of visible isolated layers.
    IsolatedLayers,
    /// Active isolated layer stack depth.
    NestingDepth,
    /// Number of backdrop captures and filters to reserve.
    BackdropBlurs,
    /// Effective blur radius in physical pixels before downsampling.
    BlurRadius,
    /// Number of active nonrectangular clip paths.
    ClipPaths,
    /// Total sample count across compositing attachments.
    OffscreenSamples,
    /// Width or height of a compositing attachment in pixels.
    AttachmentDimension,
    /// Sample count in a single compositing attachment.
    AttachmentSamples,
    /// Pixel work charged to one restricted mount.
    SandboxPixelFlux,
    /// Offscreen passes charged to one restricted mount.
    SandboxOffscreenPasses,
    /// Backdrop filter passes charged to one restricted mount.
    SandboxFilterPasses,
}

impl GpuAdmissionResource {
    pub(super) fn check(self, requested: u64, limit: impl Into<u64>) -> Result<(), RenderError> {
        let limit = limit.into();
        if requested <= limit {
            Ok(())
        } else {
            Err(RenderError::GpuAdmissionExceeded {
                resource: self,
                requested,
                limit,
            })
        }
    }
}

pub(super) struct AttachmentBudget {
    limits: GpuAdmissionLimits,
    pub(super) max_dimension: u32,
    samples: u64,
}

impl AttachmentBudget {
    pub(super) fn new(limits: GpuAdmissionLimits, device_limit: u32) -> Self {
        Self {
            limits,
            max_dimension: limits.max_attachment_dimension.min(device_limit),
            samples: 0,
        }
    }

    pub(super) fn reserve(
        &mut self,
        [width, height]: [u32; 2],
        copies: u32,
    ) -> Result<(), RenderError> {
        GpuAdmissionResource::AttachmentDimension
            .check(u64::from(width.max(height)), self.max_dimension)?;
        // Two u32 dimensions fit in u64. Check the remaining arithmetic before reservation.
        let samples = u64::from(width) * u64::from(height);
        GpuAdmissionResource::AttachmentSamples.check(
            samples,
            u64::from(self.limits.max_attachment_megapixels) * 1_000_000,
        )?;
        let total = samples
            .checked_mul(u64::from(copies))
            .and_then(|samples| self.samples.checked_add(samples))
            .ok_or(RenderError::GpuAdmissionOverflow)?;
        GpuAdmissionResource::OffscreenSamples.check(
            total,
            u64::from(self.limits.max_offscreen_megapixels) * 1_000_000,
        )?;
        self.samples = total;
        Ok(())
    }
}

/// Proves admission without extracting geometry when command and attachment upper bounds fit.
pub(super) fn needs_compositing_preflight(
    list: &DrawList,
    pass: &PreparedPass,
    retained_layers: Option<&LayerState>,
    retained_backdrop: bool,
) -> bool {
    let limits = pass.signature.admission;
    let max_extent = pass.max_texture_dimension;
    let surface_fits = pass.pixel_extent.into_iter().all(|side| side <= max_extent);
    let mut clip_depth = 0_u64;
    let mut layer_depth = 0_u64;
    let mut layers = 0_u64;
    let mut blurs = 0_u64;
    let clip_limit = u64::from(limits.max_clip_paths);
    for command in list.commands() {
        match *command {
            DrawCmd::PushClip(_) => {
                clip_depth += 1;
                if clip_depth > clip_limit {
                    return true;
                }
            }
            DrawCmd::PopClip => clip_depth = clip_depth.saturating_sub(1),
            DrawCmd::PushLayer {
                opacity,
                blend_mode,
                ..
            } => {
                layers += 1;
                layer_depth += 1;
                if layers > u64::from(limits.max_isolated_layers)
                    || layer_depth > u64::from(limits.max_nesting_depth)
                    || (!surface_fits && (opacity > 0.0 || blend_mode == BlendMode::DstIn))
                {
                    return true;
                }
            }
            DrawCmd::PopLayer => layer_depth = layer_depth.saturating_sub(1),
            DrawCmd::BackdropBlur {
                radius,
                opacity,
                corners,
                ..
            } if !pass.signature.world_space
                && radius.is_finite()
                && radius > 0.0
                && opacity > 0.0 =>
            {
                blurs += 1;
                let physical_radius = f64::from(radius) * f64::from(pass.signature.scale);
                if !surface_fits
                    || blurs > u64::from(limits.max_backdrop_blurs)
                    || physical_radius.ceil() as u64 > u64::from(limits.max_blur_radius)
                    || (clip_depth == clip_limit && corners != Default::default())
                {
                    return true;
                }
            }
            DrawCmd::Sprite { paint, .. } | DrawCmd::ExternalTexture { paint, .. }
                if clip_depth == clip_limit
                    && paint
                        .and_then(|id| list.texture_paint(id))
                        .is_some_and(|paint| paint.corners != Default::default()) =>
            {
                return true;
            }
            _ => {}
        }
    }

    if layers == 0 && blurs == 0 {
        return false;
    }
    let limit = max_extent;
    let extent = bucket_extent(pass.pixel_extent, None, limit);
    let mut upper_extent = [extent.width, extent.height];
    if retained_backdrop && blurs != 0 {
        upper_extent = [limit; 2];
    } else if layers != 0
        && let Some(retained) = retained_layers
    {
        for layer in retained.textures.iter().flatten() {
            let extent = layer.view.texture().size();
            upper_extent[0] = upper_extent[0].max(extent.width.min(limit));
            upper_extent[1] = upper_extent[1].max(extent.height.min(limit));
        }
    }
    // A blur can keep one root scene and three copies per scene-backed layer.
    // Each capture uses up to u32::BITS levels (its stride is 1 << reductions)
    // and two filter attachments. Bound all of them at the largest extent.
    let copies = if blurs == 0 {
        layers
    } else {
        1 + 3 * layers + blurs * u64::from(u32::BITS + 2)
    };
    u32::try_from(copies).ok().is_none_or(|copies| {
        AttachmentBudget::new(limits, limit)
            .reserve(upper_extent, copies)
            .is_err()
    })
}

pub(super) fn admit_attachments(
    geometry: &Geometry,
    pass: &PreparedPass,
    retained: Option<&BackdropState>,
) -> Result<(), RenderError> {
    let limits = pass.signature.admission;
    GpuAdmissionResource::IsolatedLayers.check(
        geometry.layers.active_count as u64,
        limits.max_isolated_layers,
    )?;
    let mut budget = AttachmentBudget::new(limits, pass.max_texture_dimension);
    let mut reads_root = false;
    for layer in &geometry.layers.draws {
        if let Some(extent) = layer.backing {
            // Scene-backed layers retain color, coverage and the original underlay.
            let scene = layer.uses_parent_scene();
            reads_root |= scene && layer.parent == 0;
            budget.reserve([extent.width, extent.height], if scene { 3 } else { 1 })?;
        }
    }

    let mut captures = 0;
    let root = PixelRegion::attachment(pass.pixel_extent);
    for (id, &draw) in geometry.backdrops.iter().enumerate() {
        let pixels = if let Some(scope) = draw.scope.checked_sub(1) {
            let Some(pixels) = geometry.layers.draws[scope as usize].pixels else {
                continue;
            };
            pixels
        } else {
            reads_root = true;
            root
        };
        captures += 1;
        GpuAdmissionResource::BackdropBlurs.check(captures, limits.max_backdrop_blurs)?;
        draw.reserve(&mut budget, retained, id, pixels, pass.signature.scale)?;
    }
    if reads_root {
        budget.reserve(root.size, 1)?;
    }
    Ok(())
}

pub(super) fn admit_sandbox(
    geometry: &Geometry,
    pass: &PreparedPass,
    quota: SandboxRenderQuota,
    retained: Option<&BackdropState>,
) -> Result<(), RenderError> {
    let area = |[width, height]: [u32; 2]| u64::from(width) * u64::from(height);
    let mut prefix_passes = 0_u64;
    let mut filter_passes = 0_u64;
    let scene_replay = if geometry.backdrops.is_empty() { 1 } else { 2 };
    let samples = u64::from(pass.signature.target.sample_count());
    let root = PixelRegion::attachment(pass.pixel_extent);
    let mut flux = geometry
        .sandbox_flux
        .unwrap_or_default()
        .saturating_mul(scene_replay);
    let mut reads_root = false;
    for layer in &geometry.layers.draws {
        if let (Some(extent), Some(pixels)) = (layer.backing, layer.pixels) {
            let scene = layer.uses_parent_scene();
            reads_root |= scene && layer.parent == 0;
            let passes = if scene { 4 } else { 1 };
            prefix_passes += passes;
            let clears_and_copies = if scene { 6 } else { 1 };
            let composite = if pass.signature.world_space {
                root.size
            } else {
                pixels.size
            };
            let composites =
                if scene || matches!(layer.blend_mode, BlendMode::Multiply | BlendMode::Screen) {
                    2
                } else {
                    1
                };
            flux = flux.saturating_add(
                area([extent.width, extent.height]).saturating_mul(clears_and_copies),
            );
            flux = flux.saturating_add(
                area(composite).saturating_mul(samples * composites * scene_replay),
            );
        }
    }
    for (id, &draw) in geometry.backdrops.iter().enumerate() {
        let pixels = if let Some(scope) = draw.scope.checked_sub(1) {
            let Some(pixels) = geometry.layers.draws[scope as usize].pixels else {
                continue;
            };
            pixels
        } else {
            reads_root = true;
            root
        };
        let (passes, filter_flux) = draw.filter_work(
            pixels,
            pass.signature.scale,
            samples * scene_replay,
            (retained, id, pass.max_texture_dimension),
        );
        prefix_passes += 1;
        filter_passes += passes;
        flux = flux.saturating_add(filter_flux);
    }
    if reads_root {
        flux = flux.saturating_add(area(root.size).saturating_mul(2));
    }
    GpuAdmissionResource::SandboxFilterPasses.check(filter_passes, quota.max_filter_passes)?;
    GpuAdmissionResource::SandboxOffscreenPasses
        .check(prefix_passes + filter_passes, quota.max_offscreen_passes)?;
    GpuAdmissionResource::SandboxPixelFlux.check(flux, quota.max_pixel_flux)
}
