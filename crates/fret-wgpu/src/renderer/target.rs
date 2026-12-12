//! Validated attachment keys and feature checks for the actual adapter and device.

use wgpu::{
    CompareFunction, DepthBiasState, DownlevelFlags, Face, StencilFaceState, StencilState,
    TextureFormat, TextureFormatFeatureFlags as FormatFlags, TextureFormatFeatures,
    TextureUsages as Usage,
};

use super::backdrop::ROOT_CAPTURE_USAGE;
use super::record::{full_scissor, validate_backdrop_viewport};
use super::{RenderError, WgpuUiRenderer};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct Depth {
    format: TextureFormat,
    compare: CompareFunction,
    write: bool,
    bias: DepthBiasState,
    stencil_front: StencilFaceState,
    stencil_back: StencilFaceState,
    stencil_read: u32,
    stencil_write: u32,
}

/// A pipeline key that describes the caller's render attachments and raster state.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PassTargetKey {
    color: TextureFormat,
    depth: Option<Depth>,
    cull: Option<Face>,
    samples: u32,
}

impl PassTargetKey {
    /// Creates a single-sampled target with a color attachment and no depth, stencil, or face culling.
    pub const fn new(color: TextureFormat) -> Self {
        Self {
            color,
            depth: None,
            cull: None,
            samples: 1,
        }
    }

    /// Returns the color attachment format.
    pub const fn color_format(self) -> TextureFormat {
        self.color
    }

    /// Returns the format of the depth or stencil attachment, if configured.
    pub const fn depth_format(self) -> Option<TextureFormat> {
        match self.depth {
            Some(depth) => Some(depth.format),
            None => None,
        }
    }

    /// Returns the configured depth comparison, if there is a depth or stencil attachment.
    pub const fn depth_compare(self) -> Option<CompareFunction> {
        match self.depth {
            Some(depth) => Some(depth.compare),
            None => None,
        }
    }

    /// Returns the face to cull, if culling is enabled.
    pub const fn cull_mode(self) -> Option<Face> {
        self.cull
    }

    /// Returns the sample count shared by the pass attachments.
    pub const fn sample_count(self) -> u32 {
        self.samples
    }

    /// Replaces the color format. Use [`WgpuUiRenderer::validate_target`] to check the result.
    #[must_use]
    pub const fn with_color_format(mut self, format: TextureFormat) -> Self {
        self.color = format;
        self
    }

    /// Enables an attachment with `LessEqual` comparison and depth writes off by default.
    #[must_use]
    pub const fn with_depth_format(mut self, format: TextureFormat) -> Self {
        self.depth = Some(match self.depth {
            Some(depth) => Depth { format, ..depth },
            None => Depth {
                format,
                compare: CompareFunction::LessEqual,
                write: false,
                bias: DepthBiasState {
                    constant: 0,
                    slope_scale: 0.0,
                    clamp: 0.0,
                },
                stencil_front: StencilFaceState::IGNORE,
                stencil_back: StencilFaceState::IGNORE,
                stencil_read: 0,
                stencil_write: 0,
            },
        });
        self
    }

    /// Sets the comparison for a previously configured depth attachment.
    #[must_use]
    pub const fn with_depth_compare(mut self, compare: CompareFunction) -> Self {
        if let Some(ref mut depth) = self.depth {
            depth.compare = compare;
        }
        self
    }

    /// Enables or disables depth writes for a previously configured depth attachment.
    #[must_use]
    pub const fn with_depth_write(mut self, write: bool) -> Self {
        if let Some(ref mut depth) = self.depth {
            depth.write = write;
        }
        self
    }

    /// Sets raster depth bias for a previously configured depth attachment.
    #[must_use]
    pub const fn with_depth_bias(mut self, bias: DepthBiasState) -> Self {
        if let Some(ref mut depth) = self.depth {
            depth.bias = bias;
        }
        self
    }

    /// Sets front and back stencil operations and eight-bit masks on the configured attachment.
    #[must_use]
    pub const fn with_stencil(mut self, stencil: StencilState) -> Self {
        if let Some(ref mut depth) = self.depth {
            depth.stencil_front = stencil.front;
            depth.stencil_back = stencil.back;
            depth.stencil_read = stencil.read_mask & 0xff;
            depth.stencil_write = stencil.write_mask & 0xff;
        }
        self
    }

    /// Selects face culling, or disables it with `None`.
    #[must_use]
    pub const fn with_cull_mode(mut self, cull: Option<Face>) -> Self {
        self.cull = cull;
        self
    }

    /// Selects 1, 2, 4, or 8 samples and validates the current attachments against `renderer`.
    pub fn with_sample_count(
        mut self,
        count: u32,
        renderer: &WgpuUiRenderer,
    ) -> Result<Self, RenderError> {
        self.samples = count;
        renderer.validate_target(self)?;
        Ok(self)
    }

    /// Complete native state for creating a compatible custom material pipeline.
    pub fn depth_stencil(self) -> Option<wgpu::DepthStencilState> {
        let depth = self.depth?;
        let has_depth = depth.format.has_depth_aspect();
        Some(wgpu::DepthStencilState {
            format: depth.format,
            depth_write_enabled: has_depth.then_some(depth.write),
            depth_compare: has_depth.then_some(depth.compare),
            bias: depth.bias,
            stencil: StencilState {
                front: depth.stencil_front,
                back: depth.stencil_back,
                read_mask: depth.stencil_read,
                write_mask: depth.stencil_write,
            },
        })
    }

    pub(super) fn with_read_only_depth_stencil(mut self) -> Self {
        if let Some(depth) = &mut self.depth {
            depth.write = false;
            depth.stencil_front = StencilFaceState {
                compare: depth.stencil_front.compare,
                ..StencilFaceState::IGNORE
            };
            depth.stencil_back = StencilFaceState {
                compare: depth.stencil_back.compare,
                ..StencilFaceState::IGNORE
            };
            depth.stencil_write = 0;
        }
        self
    }

    pub(super) const fn screen_depth(self) -> f32 {
        match self.depth_compare() {
            Some(CompareFunction::Greater | CompareFunction::GreaterEqual) => 1.0,
            _ => 0.0,
        }
    }
}

/// Explicit rendering capabilities and pass constraints for backdrop blur pre-passes.
/// Retains the renderer's adapter and enabled attachment features for format queries.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct BackdropCapabilities {
    /// Whether the adapter and device support offscreen backdrop capture and blur.
    pub supported: bool,
    /// Backdrop capture requires a full-attachment, zero-origin viewport (narrower scissors are supported).
    pub requires_full_attachment_viewport: bool,
    /// Whether root backdrop capture can replay host `RenderSlot` callbacks.
    pub captures_render_slots: bool,
    /// Whether custom screen-space projection matrices are supported for backdrop passes.
    pub supports_custom_projection: bool,
    attachments: AttachmentSupport,
}

impl BackdropCapabilities {
    /// Returns whether `viewport` satisfies backdrop blur's full-attachment viewport requirement.
    pub fn supports_viewport(&self, attachment_size: [u32; 2], viewport: [f32; 6]) -> bool {
        self.supported
            && self.attachments.validate_size(attachment_size).is_ok()
            && validate_backdrop_viewport(attachment_size, viewport, full_scissor(attachment_size))
                .is_ok()
    }

    /// Returns whether `target` supports root scene capture and backdrop prefix replay.
    pub fn supports_target(&self, target: PassTargetKey) -> bool {
        self.attachments
            .validate_backdrop_target(self.supported, target)
            .is_ok()
    }

    /// Checks the device, attachments and viewport for direct root scene capture.
    /// The actual pass still needs matching prepared dimensions and scissor, the screen projection,
    /// a compatible [`BackdropSource`](super::BackdropSource), compatible prefix replay materials,
    /// and sufficient [`GpuAdmissionLimits`](super::GpuAdmissionLimits).
    pub fn supports_pass(
        &self,
        target: PassTargetKey,
        attachment_size: [u32; 2],
        viewport: [f32; 6],
    ) -> bool {
        self.supports_viewport(attachment_size, viewport) && self.supports_target(target)
    }
}

pub(super) fn supports_backdrop_depth_stencil(depth: wgpu::DepthStencilState) -> bool {
    !depth.stencil.is_enabled()
        && !depth.bias.is_enabled()
        && matches!(
            depth.depth_compare,
            None | Some(
                wgpu::CompareFunction::LessEqual
                    | wgpu::CompareFunction::GreaterEqual
                    | wgpu::CompareFunction::Always
            )
        )
}

/// Features verified for the adapter used to create the renderer's device.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct RendererCapabilities {
    /// Whether vertex and fragment stages provide the storage buffers Fret needs.
    pub storage_buffers: bool,
    /// Whether the device can use anisotropic filtering for external textures.
    pub anisotropic_filtering: bool,
    /// Blendable, filterable half-float color attachments.
    pub rgba16float: bool,
    /// A blendable, filterable isolation attachment, with sRGB fallback.
    pub isolated_layer_format: Option<TextureFormat>,
    /// The offscreen linear filter and sampled scene capture are supported.
    pub backdrop: bool,
    attachments: AttachmentSupport,
}

impl RendererCapabilities {
    /// Returns the explicit pass and feature constraints for backdrop blur on this renderer.
    pub fn backdrop_capabilities(&self) -> BackdropCapabilities {
        BackdropCapabilities {
            supported: self.backdrop,
            requires_full_attachment_viewport: true,
            captures_render_slots: self.backdrop,
            supports_custom_projection: false,
            attachments: self.attachments.clone(),
        }
    }

    /// Probes rendering capabilities using an existing device and its originating adapter.
    pub fn for_device(adapter: &wgpu::Adapter, device: &wgpu::Device) -> Self {
        let limits = device.limits();
        let attachments = AttachmentSupport {
            adapter: adapter.clone(),
            enabled: device.features(),
            downlevel: adapter.get_downlevel_capabilities().flags,
            max_dimension: limits.max_texture_dimension_2d,
            guaranteed_formats: adapter.get_info().backend == wgpu::Backend::Noop
                && !device
                    .features()
                    .contains(wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES),
        };
        let storage_buffers = limits.max_storage_buffers_per_shader_stage >= 2
            && attachments
                .downlevel
                .contains(DownlevelFlags::VERTEX_STORAGE | DownlevelFlags::FRAGMENT_STORAGE);
        let supports = |format| {
            let features = attachments.format_features(format);
            features
                .flags
                .contains(FormatFlags::BLENDABLE | FormatFlags::FILTERABLE)
                && features
                    .allowed_usages
                    .contains(Usage::RENDER_ATTACHMENT | Usage::TEXTURE_BINDING | Usage::COPY_SRC)
        };
        let rgba16float = supports(TextureFormat::Rgba16Float);
        let isolated_layer_format = if rgba16float {
            Some(TextureFormat::Rgba16Float)
        } else {
            supports(TextureFormat::Rgba8UnormSrgb).then_some(TextureFormat::Rgba8UnormSrgb)
        };
        Self {
            storage_buffers,
            anisotropic_filtering: attachments
                .downlevel
                .contains(DownlevelFlags::ANISOTROPIC_FILTERING),
            rgba16float,
            isolated_layer_format,
            backdrop: storage_buffers && rgba16float,
            attachments,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct AttachmentSupport {
    adapter: wgpu::Adapter,
    enabled: wgpu::Features,
    downlevel: DownlevelFlags,
    max_dimension: u32,
    guaranteed_formats: bool,
}

impl AttachmentSupport {
    fn format_features(&self, format: TextureFormat) -> TextureFormatFeatures {
        if self.guaranteed_formats {
            return format.guaranteed_format_features(self.enabled);
        }
        restrict_format_features(
            format,
            self.adapter.get_texture_format_features(format),
            self.enabled,
            self.downlevel,
        )
    }

    fn validate_size(&self, size: [u32; 2]) -> Result<(), RenderError> {
        if size
            .into_iter()
            .all(|size| (1..=self.max_dimension).contains(&size))
        {
            Ok(())
        } else {
            Err(RenderError::InvalidAttachmentExtent)
        }
    }

    fn validate_target(
        &self,
        target: PassTargetKey,
        color: TextureFormatFeatures,
    ) -> Result<(), RenderError> {
        if !color.allowed_usages.contains(Usage::RENDER_ATTACHMENT)
            || !color.flags.contains(FormatFlags::BLENDABLE)
        {
            return Err(RenderError::UnsupportedColorFormat(target.color_format()));
        }
        let depth_flags = if let Some(depth) = target.depth_stencil() {
            let features = self.format_features(depth.format);
            if !depth.format.is_depth_stencil_format()
                || !features.allowed_usages.contains(Usage::RENDER_ATTACHMENT)
                || (!depth.format.has_stencil_aspect() && depth.stencil.is_enabled())
                || (!depth.format.has_depth_aspect() && depth.bias.is_enabled())
                || !depth.bias.slope_scale.is_finite()
                || !depth.bias.clamp.is_finite()
                || (depth.bias.clamp != 0.0
                    && !self.downlevel.contains(DownlevelFlags::DEPTH_BIAS_CLAMP))
            {
                return Err(RenderError::InvalidDepthStencil);
            }
            Some(features.flags)
        } else {
            None
        };
        validate_sample_count(target.sample_count(), color.flags, depth_flags)
    }

    fn validate_backdrop_target(
        &self,
        supported: bool,
        target: PassTargetKey,
    ) -> Result<(), RenderError> {
        if !supported {
            return Err(RenderError::UnsupportedBackdropTarget);
        }
        let color = self.format_features(target.color_format());
        if !supports_root_capture(color) {
            return Err(RenderError::UnsupportedBackdropTarget);
        }
        if target
            .depth_stencil()
            .is_some_and(|depth| !supports_backdrop_depth_stencil(depth))
        {
            return Err(RenderError::UnsupportedBackdropDepthStencil);
        }
        self.validate_target(target, color)
    }
}

fn supports_root_capture(color: TextureFormatFeatures) -> bool {
    color
        .flags
        .contains(FormatFlags::FILTERABLE | FormatFlags::BLENDABLE)
        && color.allowed_usages.contains(ROOT_CAPTURE_USAGE)
}

fn restrict_format_features(
    format: TextureFormat,
    mut supported: wgpu::TextureFormatFeatures,
    enabled: wgpu::Features,
    downlevel: wgpu::DownlevelFlags,
) -> wgpu::TextureFormatFeatures {
    use wgpu::{DownlevelFlags, Features, TextureFormatFeatureFlags as Flags};

    if !enabled.contains(format.required_features()) {
        return wgpu::TextureFormatFeatures {
            allowed_usages: wgpu::TextureUsages::empty(),
            flags: Flags::empty(),
        };
    }
    if !enabled.contains(Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES)
        && downlevel.contains(DownlevelFlags::WEBGPU_TEXTURE_FORMAT_SUPPORT)
    {
        let guaranteed = format.guaranteed_format_features(enabled);
        supported.allowed_usages &= guaranteed.allowed_usages;
        supported.flags &= guaranteed.flags;
    }
    if matches!(
        format,
        TextureFormat::R32Float | TextureFormat::Rg32Float | TextureFormat::Rgba32Float
    ) && !enabled.contains(Features::FLOAT32_FILTERABLE)
    {
        supported.flags.remove(Flags::FILTERABLE);
    }
    supported
}

fn validate_sample_count(
    count: u32,
    color: FormatFlags,
    depth: Option<FormatFlags>,
) -> Result<(), RenderError> {
    if matches!(count, 1 | 2 | 4 | 8)
        && color.sample_count_supported(count)
        && depth.is_none_or(|flags| flags.sample_count_supported(count))
    {
        Ok(())
    } else {
        Err(RenderError::UnsupportedSampleCount(count))
    }
}

impl WgpuUiRenderer {
    /// Returns the baseline limits to request when creating a device for the renderer.
    /// Indexed paint also needs three storage buffers per shader stage and, for background images,
    /// three samplers per shader stage.
    pub fn required_limits() -> wgpu::Limits {
        wgpu::Limits {
            max_storage_buffers_per_shader_stage: 2,
            ..wgpu::Limits::downlevel_defaults()
        }
    }

    /// Returns the mandatory wgpu device feature flags. The baseline requires none.
    pub const fn required_features() -> wgpu::Features {
        wgpu::Features::empty()
    }

    /// Returns the verified capabilities of this renderer's adapter and device.
    pub fn capabilities(&self) -> RendererCapabilities {
        self.capabilities.clone()
    }

    /// Returns the explicit pass and feature constraints for backdrop blur on this renderer.
    pub fn backdrop_capabilities(&self) -> BackdropCapabilities {
        self.capabilities.backdrop_capabilities()
    }

    /// Returns the target key for material pipelines drawn inside isolated layers, if supported.
    pub fn isolated_layer_target(&self) -> Option<PassTargetKey> {
        self.capabilities
            .isolated_layer_format
            .map(PassTargetKey::new)
    }

    pub(super) fn batch_target(
        &self,
        root: PassTargetKey,
        scope: u32,
    ) -> Result<PassTargetKey, RenderError> {
        if scope == 0 {
            Ok(root)
        } else {
            self.isolated_layer_target()
                .ok_or(RenderError::UnsupportedLayerTarget)
        }
    }

    pub(super) fn validate_attachment_size(&self, size: [u32; 2]) -> Result<(), RenderError> {
        self.capabilities.attachments.validate_size(size)
    }

    pub(super) fn validate_backdrop_target(
        &self,
        target: PassTargetKey,
    ) -> Result<(), RenderError> {
        self.capabilities
            .attachments
            .validate_backdrop_target(self.capabilities.backdrop, target)
    }

    /// Checks attachment formats and pipeline options before creating a material pipeline.
    pub fn validate_target(&self, target: PassTargetKey) -> Result<(), RenderError> {
        let attachments = &self.capabilities.attachments;
        attachments.validate_target(target, attachments.format_features(target.color_format()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use wgpu::{DownlevelFlags, Features, TextureFormatFeatureFlags as Flags, TextureUsages};

    #[test]
    fn sample_count_matches_every_attachment_and_rejects_out_of_contract_counts() {
        let both = Flags::MULTISAMPLE_X2 | Flags::MULTISAMPLE_X4 | Flags::MULTISAMPLE_X8;
        for (count, flag) in [
            (2, Flags::MULTISAMPLE_X2),
            (4, Flags::MULTISAMPLE_X4),
            (8, Flags::MULTISAMPLE_X8),
        ] {
            assert!(validate_sample_count(count, flag, None).is_ok());
            assert!(validate_sample_count(count, both, Some(flag)).is_ok());
            for (color, depth) in [(both - flag, Some(flag)), (flag, Some(both - flag))] {
                assert!(matches!(
                    validate_sample_count(count, color, depth),
                    Err(RenderError::UnsupportedSampleCount(value)) if value == count
                ));
            }
        }
        assert!(validate_sample_count(1, Flags::empty(), Some(Flags::empty())).is_ok());
        for count in [0, 3, 16, u32::MAX] {
            assert!(matches!(
                validate_sample_count(count, Flags::all(), Some(Flags::all())),
                Err(RenderError::UnsupportedSampleCount(value)) if value == count
            ));
        }
    }

    #[test]
    fn sample_counts_require_hardware_support_and_device_enablement() {
        let hardware = wgpu::TextureFormatFeatures {
            allowed_usages: TextureUsages::RENDER_ATTACHMENT,
            flags: Flags::MULTISAMPLE_X2 | Flags::MULTISAMPLE_X8,
        };
        let webgpu = DownlevelFlags::WEBGPU_TEXTURE_FORMAT_SUPPORT;
        let native = Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES;
        for format in [TextureFormat::Rgba8Unorm, TextureFormat::Depth32Float] {
            for (enabled, downlevel, expected) in [
                (Features::empty(), webgpu, &[1][..]),
                (native, webgpu, &[1, 2, 8][..]),
                (Features::empty(), DownlevelFlags::empty(), &[1, 2, 8][..]),
            ] {
                let features = restrict_format_features(format, hardware, enabled, downlevel);
                assert_eq!(features.flags.supported_sample_counts(), expected);
            }
        }
        let unsupported_format = restrict_format_features(
            TextureFormat::Depth32FloatStencil8,
            hardware,
            native,
            webgpu,
        );
        assert!(unsupported_format.allowed_usages.is_empty());
    }

    #[test]
    fn root_capture_requires_filterability_and_every_scratch_usage() {
        let hardware = wgpu::TextureFormatFeatures {
            allowed_usages: ROOT_CAPTURE_USAGE,
            flags: Flags::BLENDABLE | Flags::FILTERABLE,
        };
        let format = TextureFormat::R32Float;
        let blendable = restrict_format_features(
            format,
            hardware,
            Features::FLOAT32_BLENDABLE,
            DownlevelFlags::WEBGPU_TEXTURE_FORMAT_SUPPORT,
        );
        assert!(blendable.flags.contains(Flags::BLENDABLE));
        assert!(!supports_root_capture(blendable));
        assert!(supports_root_capture(restrict_format_features(
            format,
            hardware,
            Features::FLOAT32_BLENDABLE | Features::FLOAT32_FILTERABLE,
            DownlevelFlags::WEBGPU_TEXTURE_FORMAT_SUPPORT,
        )));
        for usage in [
            Usage::RENDER_ATTACHMENT,
            Usage::TEXTURE_BINDING,
            Usage::COPY_SRC,
            Usage::COPY_DST,
        ] {
            assert!(!supports_root_capture(TextureFormatFeatures {
                allowed_usages: ROOT_CAPTURE_USAGE - usage,
                ..hardware
            }));
        }
    }

    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn backdrop_capabilities_report_viewport_render_slot_and_depth_constraints() {
        let (adapter, device, _) = super::super::noop_device();
        let mut capabilities = RendererCapabilities::for_device(&adapter, &device);
        // Noop supplies limits but does not report color attachment support.
        capabilities.backdrop = true;
        let supported = capabilities.backdrop_capabilities();
        assert!(supported.supported);
        assert!(supported.requires_full_attachment_viewport);
        assert!(supported.captures_render_slots);
        assert!(!supported.supports_custom_projection);

        let full = [0.0, 0.0, 1280.0, 720.0, 0.0, 1.0];
        let sub_viewport = [16.0, 24.0, 640.0, 360.0, 0.0, 1.0];
        let plain = PassTargetKey::new(TextureFormat::Bgra8UnormSrgb);
        let compatible_depth = plain.with_depth_format(TextureFormat::Depth32Float);
        let strict_depth = compatible_depth.with_depth_compare(wgpu::CompareFunction::Less);
        assert!(supported.supports_viewport([1280, 720], full));
        assert!(!supported.supports_viewport([1280, 720], sub_viewport));
        for size in [
            [0, 720],
            [device.limits().max_texture_dimension_2d + 1, 720],
        ] {
            assert!(!supported.supports_viewport(size, super::super::record::full_viewport(size)));
        }
        assert!(supports_backdrop_depth_stencil(
            compatible_depth.depth_stencil().unwrap()
        ));
        assert!(!supports_backdrop_depth_stencil(
            strict_depth.depth_stencil().unwrap()
        ));

        capabilities.backdrop = false;
        let unsupported = capabilities.backdrop_capabilities();
        assert!(!unsupported.supports_viewport([1280, 720], full));
        assert!(!unsupported.supports_target(plain));
        assert!(!unsupported.supports_pass(plain, [1280, 720], full));
    }
}
