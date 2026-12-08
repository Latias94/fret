use fret_render::{Color, ColorTransfer};
use fret_wgpu::{UiPassState, WgpuUiRenderer};

use super::{GpuError, SharedGpuContext, gpu_error};

/// Output color policy for a native presentation.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub enum DisplayColor {
    #[default]
    Sdr,
    /// Prefer an extended-linear surface when the adapter and display support it.
    /// `None` uses the platform's SDR white point. `Some` supplies white in nits
    /// on platforms that report absolute luminance.
    Hdr { paper_white_nits: Option<f32> },
}

#[derive(Clone, Copy)]
pub(crate) struct GpuOptions {
    pub(crate) clear_color: Color,
    pub(crate) present_mode: wgpu::PresentMode,
    pub(crate) transparent: bool,
    pub(crate) color: DisplayColor,
}

fn presentation_color(
    caps: &wgpu::SurfaceCapabilities,
    policy: DisplayColor,
    display: &wgpu::DisplayHdrInfo,
) -> Option<(wgpu::TextureFormat, wgpu::SurfaceColorSpace, f32)> {
    use wgpu::{SurfaceColorSpace as Space, SurfaceColorSpaces as Spaces, TextureFormat};

    let hdr_supported = caps.format_capabilities.iter().any(|entry| {
        entry.format == TextureFormat::Rgba16Float
            && entry.color_spaces.contains(Spaces::EXTENDED_SRGB_LINEAR)
    });
    if let DisplayColor::Hdr { paper_white_nits } = policy
        && hdr_supported
        && display
            .tone_map_headroom()
            .is_none_or(|headroom| headroom > 1.0)
    {
        // One scRGB unit encodes 80 nits on platforms with an absolute white point.
        // On EDR it encodes display-relative SDR white.
        let white = display.luminance.map_or(1.0, |luminance| {
            paper_white_nits
                .filter(|white| white.is_finite() && *white > 0.0)
                .or(luminance.sdr_white_nits)
                .unwrap_or(80.0)
                / 80.0
        });
        return Some((TextureFormat::Rgba16Float, Space::ExtendedSrgbLinear, white));
    }
    let format = caps
        .formats
        .iter()
        .copied()
        .find(|format| format.is_srgb())
        .or_else(|| {
            caps.formats
                .iter()
                .copied()
                .find(|format| *format != TextureFormat::Rgba16Float)
        })?;
    Some((format, Space::Auto, 1.0))
}

pub(crate) fn config_from_capabilities(
    caps: &wgpu::SurfaceCapabilities,
    size: [u32; 2],
    limit: u32,
    options: GpuOptions,
    display: &wgpu::DisplayHdrInfo,
) -> Option<(wgpu::SurfaceConfiguration, f32)> {
    use wgpu::{CompositeAlphaMode as Alpha, PresentMode};

    let [width, height] = size.map(|axis| axis.min(limit));
    let (format, color_space, white) = presentation_color(caps, options.color, display)?;
    if caps.present_modes.is_empty() {
        return None;
    }
    let present_mode = match options.present_mode {
        mode @ (PresentMode::AutoVsync | PresentMode::AutoNoVsync) => mode,
        mode if caps.present_modes.contains(&mode) => mode,
        _ => PresentMode::AutoVsync,
    };
    let alpha_mode = if options.transparent {
        [Alpha::PreMultiplied, Alpha::Inherit, Alpha::PostMultiplied]
            .into_iter()
            .find(|mode| caps.alpha_modes.contains(mode))
            .unwrap_or(Alpha::Auto)
    } else {
        Alpha::Auto
    };
    Some((
        wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            color_space,
            width: width.max(1),
            height: height.max(1),
            present_mode,
            desired_maximum_frame_latency: 2,
            alpha_mode,
            view_formats: Vec::new(),
        },
        white,
    ))
}

pub(crate) fn window_clear(
    color: Color,
    format: wgpu::TextureFormat,
    linear_hdr: bool,
    white: f32,
) -> wgpu::Color {
    let encode = |channel: f32| {
        let channel = f64::from(channel);
        let encoded = if linear_hdr {
            channel * f64::from(white)
        } else if format.is_srgb() {
            channel
        } else {
            let channel = channel.clamp(0.0, 1.0);
            if channel <= 0.0031308 {
                12.92 * channel
            } else {
                1.055 * channel.powf(1.0 / 2.4) - 0.055
            }
        };
        encoded * f64::from(color.a)
    };
    wgpu::Color {
        r: encode(color.r),
        g: encode(color.g),
        b: encode(color.b),
        a: f64::from(color.a),
    }
}

pub(crate) fn native_pass(
    renderer: &WgpuUiRenderer,
    format: wgpu::TextureFormat,
    linear_hdr: bool,
    white: f32,
) -> UiPassState {
    let mut pass = renderer.create_pass_state();
    pass.set_glyph_display_transfer(ColorTransfer::Srgb);
    if linear_hdr {
        pass.set_hdr_white_scale(white);
    } else if !format.is_srgb() {
        pass.set_target_encoding(ColorTransfer::Srgb);
    }
    pass
}

pub(crate) struct WindowGpu {
    pub(crate) pass: UiPassState,
    pub(crate) surface: wgpu::Surface<'static>,
    pub(crate) config: wgpu::SurfaceConfiguration,
    pub(crate) clear_color: wgpu::Color,
    pub(crate) paper_white: f32,
}

impl WindowGpu {
    pub(crate) fn record(
        &mut self,
        renderer: &WgpuUiRenderer,
        encoder: &mut wgpu::CommandEncoder,
        texture: &wgpu::Texture,
        slots: impl for<'pass> FnMut(fret_wgpu::RenderSlotCall, &mut wgpu::RenderPass<'pass>),
    ) -> Result<(), fret_wgpu::RenderError> {
        let extent = [texture.width(), texture.height()];
        renderer.prepare_layers(
            &mut self.pass,
            encoder,
            extent,
            fret_wgpu::BackdropSource::Clear(self.clear_color),
        )?;
        let view = texture.create_view(&Default::default());
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
                resolve_target: None,
                depth_slice: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(self.clear_color),
                    store: wgpu::StoreOp::Store,
                },
            })],
            ..Default::default()
        });
        renderer.render_screen_with_slots(
            &self.pass,
            &mut fret_wgpu::UiRenderPass::new(&mut pass, extent),
            slots,
        )
    }

    pub(crate) fn new(
        surface: wgpu::Surface<'static>,
        gpu: &SharedGpuContext,
        size: [u32; 2],
        options: GpuOptions,
    ) -> Result<Option<Self>, GpuError> {
        if gpu.errors.is_lost() {
            return Ok(None);
        }
        let color = |surface: &wgpu::Surface<'_>| {
            let caps = surface.get_capabilities(&gpu.adapter);
            let display = if matches!(options.color, DisplayColor::Hdr { .. }) {
                surface.display_hdr_info(&gpu.adapter)
            } else {
                wgpu::DisplayHdrInfo::default()
            };
            config_from_capabilities(
                &caps,
                size,
                gpu.device.limits().max_texture_dimension_2d,
                options,
                &display,
            )
            .ok_or_else(|| gpu_error("window surface unsupported by shared adapter"))
        };
        let (config, paper_white) = color(&surface)?;
        Ok(gpu.errors.if_live(|| {
            surface.configure(&gpu.device, &config);
            let hdr = config.color_space == wgpu::SurfaceColorSpace::ExtendedSrgbLinear;
            let pass = native_pass(&gpu.renderer, config.format, hdr, paper_white);
            let clear_color = window_clear(options.clear_color, config.format, hdr, paper_white);
            Self {
                pass,
                surface,
                config,
                clear_color,
                paper_white,
            }
        }))
    }
}
