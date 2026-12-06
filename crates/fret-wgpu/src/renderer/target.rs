//! Validated attachment keys and feature checks for the actual adapter and device.

use wgpu::{
    CompareFunction, DepthBiasState, Face, StencilFaceState, StencilState, TextureFormat,
    TextureFormatFeatureFlags as FormatFlags,
};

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
    pub const fn new(color: TextureFormat) -> Self {
        Self {
            color,
            depth: None,
            cull: None,
            samples: 1,
        }
    }

    pub const fn color_format(self) -> TextureFormat {
        self.color
    }

    pub const fn depth_format(self) -> Option<TextureFormat> {
        match self.depth {
            Some(depth) => Some(depth.format),
            None => None,
        }
    }

    pub const fn depth_compare(self) -> Option<CompareFunction> {
        match self.depth {
            Some(depth) => Some(depth.compare),
            None => None,
        }
    }

    pub const fn cull_mode(self) -> Option<Face> {
        self.cull
    }

    pub const fn sample_count(self) -> u32 {
        self.samples
    }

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

    #[must_use]
    pub const fn with_depth_compare(mut self, compare: CompareFunction) -> Self {
        if let Some(ref mut depth) = self.depth {
            depth.compare = compare;
        }
        self
    }

    #[must_use]
    pub const fn with_depth_write(mut self, write: bool) -> Self {
        if let Some(ref mut depth) = self.depth {
            depth.write = write;
        }
        self
    }

    #[must_use]
    pub const fn with_depth_bias(mut self, bias: DepthBiasState) -> Self {
        if let Some(ref mut depth) = self.depth {
            depth.bias = bias;
        }
        self
    }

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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct BackdropCapabilities {
    /// Whether the adapter and device support offscreen backdrop capture and blur.
    pub supported: bool,
    /// Backdrop capture requires a full-attachment, zero-origin viewport (narrower scissors are supported).
    pub requires_full_attachment_viewport: bool,
    /// Whether root backdrop capture invokes host `RenderSlot` callbacks.
    pub captures_render_slots: bool,
    /// Whether custom screen-space projection matrices are supported for backdrop passes.
    pub supports_custom_projection: bool,
}

impl BackdropCapabilities {
    /// Returns whether `viewport` satisfies backdrop blur's full-attachment viewport requirement.
    pub fn supports_viewport(&self, attachment_size: [u32; 2], viewport: [f32; 6]) -> bool {
        self.supported && viewport == super::record::full_viewport(attachment_size)
    }

    /// Returns whether `target` has a compatible depth/stencil state for backdrop prefix replay.
    pub fn supports_target(&self, target: PassTargetKey) -> bool {
        self.supported
            && target
                .depth_stencil()
                .is_none_or(supports_backdrop_depth_stencil)
    }

    /// Returns whether a pass with `target`, `attachment_size`, and `viewport` can run backdrop blur directly.
    /// When `false` because of a sub-viewport, render into a dedicated attachment of that size and composite.
    pub fn supports_pass(
        &self,
        target: PassTargetKey,
        attachment_size: [u32; 2],
        viewport: [f32; 6],
    ) -> bool {
        self.supports_target(target) && self.supports_viewport(attachment_size, viewport)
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
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct RendererCapabilities {
    pub storage_buffers: bool,
    pub anisotropic_filtering: bool,
    /// Blendable, filterable half-float color attachments.
    pub rgba16float: bool,
    /// A blendable, filterable isolation attachment, with sRGB fallback.
    pub isolated_layer_format: Option<TextureFormat>,
    /// The offscreen linear filter and sampled scene capture are supported.
    pub backdrop: bool,
}

impl RendererCapabilities {
    /// Returns the explicit pass and feature constraints for backdrop blur on this renderer.
    pub const fn backdrop_capabilities(&self) -> BackdropCapabilities {
        BackdropCapabilities {
            supported: self.backdrop,
            requires_full_attachment_viewport: true,
            captures_render_slots: false,
            supports_custom_projection: false,
        }
    }
    pub fn for_device(adapter: &wgpu::Adapter, device: &wgpu::Device) -> Self {
        use wgpu::{DownlevelFlags, TextureFormatFeatureFlags as Flags};
        let limits = device.limits();
        let downlevel = adapter.get_downlevel_capabilities();
        let storage_buffers = limits.max_storage_buffers_per_shader_stage >= 2
            && downlevel
                .flags
                .contains(DownlevelFlags::VERTEX_STORAGE | DownlevelFlags::FRAGMENT_STORAGE);
        let supports = |format| {
            let features = enabled_format_features(adapter, device, format);
            features
                .flags
                .contains(Flags::BLENDABLE | Flags::FILTERABLE)
                && features.allowed_usages.contains(
                    wgpu::TextureUsages::RENDER_ATTACHMENT
                        | wgpu::TextureUsages::TEXTURE_BINDING
                        | wgpu::TextureUsages::COPY_SRC,
                )
        };
        let rgba16float = supports(TextureFormat::Rgba16Float);
        let isolated_layer_format = if rgba16float {
            Some(TextureFormat::Rgba16Float)
        } else {
            supports(TextureFormat::Rgba8UnormSrgb).then_some(TextureFormat::Rgba8UnormSrgb)
        };
        Self {
            storage_buffers,
            anisotropic_filtering: downlevel
                .flags
                .contains(DownlevelFlags::ANISOTROPIC_FILTERING),
            rgba16float,
            isolated_layer_format,
            backdrop: storage_buffers && rgba16float,
        }
    }
}

fn enabled_format_features(
    adapter: &wgpu::Adapter,
    device: &wgpu::Device,
    format: TextureFormat,
) -> wgpu::TextureFormatFeatures {
    let enabled = device.features();
    let supported = adapter.get_texture_format_features(format);
    restrict_format_features(
        format,
        supported,
        enabled,
        adapter.get_downlevel_capabilities().flags,
    )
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
    pub fn required_limits() -> wgpu::Limits {
        wgpu::Limits {
            max_storage_buffers_per_shader_stage: 2,
            ..wgpu::Limits::downlevel_defaults()
        }
    }

    pub const fn required_features() -> wgpu::Features {
        wgpu::Features::empty()
    }

    pub fn capabilities(&self) -> RendererCapabilities {
        self.capabilities
    }

    /// Returns the explicit pass and feature constraints for backdrop blur on this renderer.
    pub fn backdrop_capabilities(&self) -> BackdropCapabilities {
        self.capabilities.backdrop_capabilities()
    }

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

    pub(super) fn format_features(&self, format: TextureFormat) -> wgpu::TextureFormatFeatures {
        enabled_format_features(&self.adapter, &self.device, format)
    }

    /// Checks attachment formats and pipeline options before creating a material pipeline.
    pub fn validate_target(&self, target: PassTargetKey) -> Result<(), RenderError> {
        use wgpu::{TextureFormatFeatureFlags as Flags, TextureUsages as Usage};
        let color = self.format_features(target.color_format());
        if !color.allowed_usages.contains(Usage::RENDER_ATTACHMENT)
            || !color.flags.contains(Flags::BLENDABLE)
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
                    && !self
                        .adapter
                        .get_downlevel_capabilities()
                        .flags
                        .contains(wgpu::DownlevelFlags::DEPTH_BIAS_CLAMP))
            {
                return Err(RenderError::InvalidDepthStencil);
            }
            Some(features.flags)
        } else {
            None
        };
        validate_sample_count(target.sample_count(), color.flags, depth_flags)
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
    fn backdrop_capabilities_report_viewport_render_slot_and_depth_constraints() {
        let supported = RendererCapabilities {
            storage_buffers: true,
            anisotropic_filtering: false,
            rgba16float: true,
            isolated_layer_format: Some(TextureFormat::Rgba16Float),
            backdrop: true,
        }
        .backdrop_capabilities();
        assert!(supported.supported);
        assert!(supported.requires_full_attachment_viewport);
        assert!(!supported.captures_render_slots);
        assert!(!supported.supports_custom_projection);

        let full = [0.0, 0.0, 1280.0, 720.0, 0.0, 1.0];
        let sub_viewport = [16.0, 24.0, 640.0, 360.0, 0.0, 1.0];
        let plain = PassTargetKey::new(TextureFormat::Bgra8UnormSrgb);
        let compatible_depth = plain.with_depth_format(TextureFormat::Depth32Float);
        let strict_depth = compatible_depth.with_depth_compare(wgpu::CompareFunction::Less);
        assert!(supported.supports_viewport([1280, 720], full));
        assert!(!supported.supports_viewport([1280, 720], sub_viewport));
        assert!(supported.supports_pass(plain, [1280, 720], full));
        assert!(!supported.supports_pass(plain, [1280, 720], sub_viewport));
        assert!(supported.supports_target(compatible_depth));
        assert!(!supported.supports_target(strict_depth));

        let unsupported = RendererCapabilities {
            storage_buffers: false,
            anisotropic_filtering: false,
            rgba16float: false,
            isolated_layer_format: None,
            backdrop: false,
        }
        .backdrop_capabilities();
        assert!(!unsupported.supports_viewport([1280, 720], full));
        assert!(!unsupported.supports_target(plain));
        assert!(!unsupported.supports_pass(plain, [1280, 720], full));
    }
}
