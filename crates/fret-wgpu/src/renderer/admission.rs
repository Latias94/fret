use super::{BackdropState, Geometry, PreparedPass, RenderError, layers::PixelRegion};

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
        }
    }
}

/// Resource named by a GPU admission rejection. Pixel budgets report physical samples.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum GpuAdmissionResource {
    IsolatedLayers,
    NestingDepth,
    BackdropBlurs,
    BlurRadius,
    ClipPaths,
    OffscreenSamples,
    AttachmentDimension,
    AttachmentSamples,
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
