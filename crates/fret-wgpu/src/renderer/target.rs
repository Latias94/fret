//! Validated attachment keys and feature checks for the actual adapter and device.

use wgpu::{CompareFunction, DepthBiasState, Face, StencilFaceState, StencilState, TextureFormat};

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

    pub const fn with_sample_count(mut self, count: u32) -> Result<Self, RenderError> {
        if !matches!(count, 1 | 4) {
            return Err(RenderError::UnsupportedSampleCount(count));
        }
        self.samples = count;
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

/// Features verified for the adapter used to create the renderer's device.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct RendererCapabilities {
    pub storage_buffers: bool,
    /// Blendable, filterable half-float color attachments.
    pub rgba16float: bool,
    /// A blendable, filterable isolation attachment, with sRGB fallback.
    pub isolated_layer_format: Option<TextureFormat>,
    /// The offscreen linear filter and sampled scene capture are supported.
    pub backdrop: bool,
}

impl RendererCapabilities {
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
    if !enabled.contains(format.required_features()) {
        return wgpu::TextureFormatFeatures {
            allowed_usages: wgpu::TextureUsages::empty(),
            flags: wgpu::TextureFormatFeatureFlags::empty(),
        };
    }
    let supported = adapter.get_texture_format_features(format);
    if enabled.contains(wgpu::Features::TEXTURE_ADAPTER_SPECIFIC_FORMAT_FEATURES) {
        supported
    } else {
        let enabled = format.guaranteed_format_features(enabled);
        wgpu::TextureFormatFeatures {
            allowed_usages: enabled.allowed_usages & supported.allowed_usages,
            flags: enabled.flags & supported.flags,
        }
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
        if !color.flags.sample_count_supported(target.sample_count()) {
            return Err(RenderError::UnsupportedSampleCount(target.sample_count()));
        }
        if let Some(depth) = target.depth_stencil() {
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
            if !features.flags.sample_count_supported(target.sample_count()) {
                return Err(RenderError::UnsupportedSampleCount(target.sample_count()));
            }
        }
        Ok(())
    }
}
