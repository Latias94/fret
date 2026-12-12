use fret_render::{Color, ColorTransfer};
use fret_wgpu::{UiPassState, WgpuUiRenderer};

use super::{GpuError, SharedGpuContext, gpu::checked_surface_configuration, gpu_error};

/// Output color policy for a native presentation.
#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub enum DisplayColor {
    #[default]
    Sdr,
    /// Prefer a linear extended-sRGB attachment with unit SDR white, preserving sRGB
    /// primaries and allowing wide-gamut values without requiring HDR headroom.
    WideSdr,
    /// Prefer an extended-linear surface when the adapter and display support it.
    /// `None` uses the platform's SDR white point. `Some` supplies white in nits
    /// on platforms that report absolute luminance.
    Hdr { paper_white_nits: Option<f32> },
}

#[derive(Debug, Clone, Copy)]
pub struct GpuOptions {
    pub clear_color: Color,
    pub present_mode: wgpu::PresentMode,
    pub transparent: bool,
    pub color: DisplayColor,
}

impl Default for GpuOptions {
    fn default() -> Self {
        Self {
            clear_color: Color::BLACK,
            present_mode: wgpu::PresentMode::AutoVsync,
            transparent: false,
            color: DisplayColor::Sdr,
        }
    }
}

/// Native presentation settings and a low-latency swapchain hint.
#[derive(Debug, Clone, Copy)]
pub struct SwapchainPolicy {
    pub options: GpuOptions,
    /// The desired frame latency, clamped to 1–3 during configuration.
    pub max_frame_latency: u32,
}

impl Default for SwapchainPolicy {
    fn default() -> Self {
        Self::new(GpuOptions::default())
    }
}

impl SwapchainPolicy {
    /// Uses the normal two-frame latency hint.
    pub const fn new(options: GpuOptions) -> Self {
        Self {
            options,
            max_frame_latency: 2,
        }
    }

    /// Uses one frame of latency for a transient window such as a popup.
    pub const fn transient(options: GpuOptions) -> Self {
        Self {
            options,
            max_frame_latency: 1,
        }
    }
}

fn presentation_color(
    caps: &wgpu::SurfaceCapabilities,
    policy: DisplayColor,
    display: &wgpu::DisplayHdrInfo,
) -> Option<(wgpu::TextureFormat, wgpu::SurfaceColorSpace, f32)> {
    use wgpu::{SurfaceColorSpace as Space, SurfaceColorSpaces as Spaces, TextureFormat};

    let extended_linear = caps.format_capabilities.iter().any(|entry| {
        entry.format == TextureFormat::Rgba16Float
            && entry.color_spaces.contains(Spaces::EXTENDED_SRGB_LINEAR)
    });
    if policy == DisplayColor::WideSdr && extended_linear {
        return Some((TextureFormat::Rgba16Float, Space::ExtendedSrgbLinear, 1.0));
    }
    if let DisplayColor::Hdr { paper_white_nits } = policy
        && extended_linear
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

pub fn config_from_capabilities(
    caps: &wgpu::SurfaceCapabilities,
    size: [u32; 2],
    limit: u32,
    options: GpuOptions,
    display: &wgpu::DisplayHdrInfo,
) -> Option<(wgpu::SurfaceConfiguration, f32)> {
    config_from_capabilities_with_policy(caps, size, limit, SwapchainPolicy::new(options), display)
}

/// Selects a compatible format, display color space, present mode, and latency hint.
pub fn config_from_capabilities_with_policy(
    caps: &wgpu::SurfaceCapabilities,
    size: [u32; 2],
    limit: u32,
    policy: SwapchainPolicy,
    display: &wgpu::DisplayHdrInfo,
) -> Option<(wgpu::SurfaceConfiguration, f32)> {
    use wgpu::{CompositeAlphaMode as Alpha, PresentMode};

    let SwapchainPolicy {
        options,
        max_frame_latency,
    } = policy;
    let [width, height] = size.map(|axis| axis.min(limit));
    let (format, color_space, white) = presentation_color(caps, options.color, display)?;
    if limit == 0
        || caps.present_modes.is_empty()
        || !caps.usages.contains(wgpu::TextureUsages::RENDER_ATTACHMENT)
    {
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
            desired_maximum_frame_latency: max_frame_latency.clamp(1, 3),
            alpha_mode,
            view_formats: Vec::new(),
        },
        white,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use wgpu::{
        CompositeAlphaMode as Alpha, PresentMode, SurfaceColorSpace as Space,
        SurfaceColorSpaces as Spaces, TextureFormat as Format,
    };

    fn capabilities() -> wgpu::SurfaceCapabilities {
        wgpu::SurfaceCapabilities {
            formats: vec![Format::Bgra8Unorm, Format::Bgra8UnormSrgb],
            format_capabilities: vec![
                wgpu::SurfaceFormatCapabilities {
                    format: Format::Bgra8UnormSrgb,
                    color_spaces: Spaces::SRGB,
                },
                wgpu::SurfaceFormatCapabilities {
                    format: Format::Rgba16Float,
                    color_spaces: Spaces::EXTENDED_SRGB | Spaces::EXTENDED_SRGB_LINEAR,
                },
            ],
            present_modes: vec![PresentMode::Fifo],
            alpha_modes: vec![Alpha::PreMultiplied],
            usages: wgpu::TextureUsages::RENDER_ATTACHMENT,
        }
    }

    #[test]
    fn wide_sdr_keeps_linear_srgb_colors_and_falls_back_without_extended_linear_support() {
        let mut caps = capabilities();
        let options = GpuOptions {
            color: DisplayColor::WideSdr,
            ..Default::default()
        };
        let display = wgpu::DisplayHdrInfo::default();
        let (wide, white) =
            config_from_capabilities(&caps, [800, 600], 4096, options, &display).unwrap();
        assert_eq!(
            (wide.format, wide.color_space, white),
            (Format::Rgba16Float, Space::ExtendedSrgbLinear, 1.0)
        );
        let clear = window_clear(
            Color::from_linear(0.75, 0.25, 0.0, 0.5),
            wide.format,
            wide.color_space == Space::ExtendedSrgbLinear,
            white,
        );
        assert_eq!(
            [clear.r, clear.g, clear.b, clear.a],
            [0.375, 0.125, 0.0, 0.5]
        );
        caps.format_capabilities[1].color_spaces = Spaces::EXTENDED_SRGB | Spaces::DISPLAY_P3;
        let (fallback, white) =
            config_from_capabilities(&caps, [800, 600], 4096, options, &display).unwrap();
        assert_eq!(
            (fallback.format, fallback.color_space, white),
            (Format::Bgra8UnormSrgb, Space::Auto, 1.0)
        );
    }

    #[test]
    fn swapchain_policy_clamps_latency_extent_and_unsupported_present_modes() {
        let caps = capabilities();
        let display = wgpu::DisplayHdrInfo::default();
        let options = GpuOptions {
            transparent: true,
            present_mode: PresentMode::Immediate,
            ..Default::default()
        };
        assert_eq!(SwapchainPolicy::default().max_frame_latency, 2);
        assert_eq!(SwapchainPolicy::transient(options).max_frame_latency, 1);
        for (requested, expected) in [(0, 1), (1, 1), (2, 2), (3, 3), (u32::MAX, 3)] {
            let policy = SwapchainPolicy {
                max_frame_latency: requested,
                options,
            };
            let (config, _) =
                config_from_capabilities_with_policy(&caps, [0, 5000], 1024, policy, &display)
                    .unwrap();
            assert_eq!(config.desired_maximum_frame_latency, expected);
            assert_eq!((config.width, config.height), (1, 1024));
            assert_eq!(config.present_mode, PresentMode::AutoVsync);
            assert_eq!(config.alpha_mode, Alpha::PreMultiplied);
        }
        assert!(
            config_from_capabilities(
                &wgpu::SurfaceCapabilities::default(),
                [800, 600],
                4096,
                options,
                &display
            )
            .is_none()
        );
    }
}

pub fn window_clear(
    color: Color,
    format: wgpu::TextureFormat,
    extended_linear: bool,
    white: f32,
) -> wgpu::Color {
    let encode = |channel: f32| {
        let channel = f64::from(channel);
        let encoded = if extended_linear {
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

pub fn native_pass(
    renderer: &WgpuUiRenderer,
    format: wgpu::TextureFormat,
    extended_linear: bool,
    white: f32,
) -> UiPassState {
    let mut pass = renderer.create_pass_state();
    pass.set_glyph_display_transfer(ColorTransfer::Srgb);
    if extended_linear {
        pass.set_hdr_white_scale(white);
    } else if !format.is_srgb() {
        pass.set_target_encoding(ColorTransfer::Srgb);
    }
    pass
}

#[derive(Debug)]
pub struct WindowGpu {
    pub pass: UiPassState,
    pub surface: wgpu::Surface<'static>,
    pub config: wgpu::SurfaceConfiguration,
    pub clear_color: wgpu::Color,
    pub paper_white: f32,
}

impl WindowGpu {
    /// Records layer prepasses and the main pass. Use [`super::RenderSlots::same_pass_callback`]
    /// to dispatch only opt-in bindings during backdrop capture. A raw callback must
    /// inspect `RenderSlotCall::backdrop_prefix` to opt out of replay itself.
    pub fn record(
        &mut self,
        renderer: &WgpuUiRenderer,
        encoder: &mut wgpu::CommandEncoder,
        texture: &wgpu::Texture,
        slots: impl for<'pass> FnMut(fret_wgpu::RenderSlotCall, &mut wgpu::RenderPass<'pass>),
    ) -> Result<(), fret_wgpu::RenderError> {
        record_window_frame(
            renderer,
            &mut self.pass,
            encoder,
            texture,
            self.clear_color,
            slots,
        )
    }

    pub fn new(
        surface: wgpu::Surface<'static>,
        gpu: &SharedGpuContext,
        size: [u32; 2],
        options: GpuOptions,
    ) -> Result<Option<Self>, GpuError> {
        Self::new_with_policy(surface, gpu, size, SwapchainPolicy::new(options))
    }

    /// Configures a swapchain with a caller-provided policy. On the web this uses
    /// the host's uncaptured-error observer. Use [`Self::new_with_policy_async`]
    /// to await browser validation before returning the swapchain.
    #[cfg(not(target_arch = "wasm32"))]
    pub fn new_with_policy(
        surface: wgpu::Surface<'static>,
        gpu: &SharedGpuContext,
        size: [u32; 2],
        policy: SwapchainPolicy,
    ) -> Result<Option<Self>, GpuError> {
        use std::{
            future::Future,
            task::{Context, Poll, Waker},
        };

        let operation = Self::new_with_policy_async(surface, gpu, size, policy);
        match std::pin::pin!(operation).poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(result) => result,
            Poll::Pending => Err(gpu_error(
                "surface configuration requires WindowGpu::new_with_policy_async",
            )),
        }
    }

    #[cfg(target_arch = "wasm32")]
    pub fn new_with_policy(
        surface: wgpu::Surface<'static>,
        gpu: &SharedGpuContext,
        size: [u32; 2],
        policy: SwapchainPolicy,
    ) -> Result<Option<Self>, GpuError> {
        if gpu.errors.is_lost() {
            return Ok(None);
        }
        let (config, paper_white) = select_configuration(&surface, gpu, size, policy)?;
        surface.configure(&gpu.device, &config);
        Ok(gpu
            .errors
            .if_live(|| Self::configured(surface, gpu, config, paper_white, policy)))
    }

    /// Configures a swapchain with the default latency, awaiting backend validation.
    pub async fn new_async(
        surface: wgpu::Surface<'static>,
        gpu: &SharedGpuContext,
        size: [u32; 2],
        options: GpuOptions,
    ) -> Result<Option<Self>, GpuError> {
        Self::new_with_policy_async(surface, gpu, size, SwapchainPolicy::new(options)).await
    }

    /// Configures a swapchain and resolves validation and allocation errors before acquiring.
    pub async fn new_with_policy_async(
        surface: wgpu::Surface<'static>,
        gpu: &SharedGpuContext,
        size: [u32; 2],
        policy: SwapchainPolicy,
    ) -> Result<Option<Self>, GpuError> {
        if gpu.errors.is_lost() {
            return Ok(None);
        }
        let (config, paper_white) = select_configuration(&surface, gpu, size, policy)?;
        if !checked_surface_configuration(&gpu.device, &gpu.errors, || {
            surface.configure(&gpu.device, &config);
        })
        .await?
        {
            return Ok(None);
        }
        Ok(Some(Self::configured(
            surface,
            gpu,
            config,
            paper_white,
            policy,
        )))
    }

    fn configured(
        surface: wgpu::Surface<'static>,
        gpu: &SharedGpuContext,
        config: wgpu::SurfaceConfiguration,
        paper_white: f32,
        policy: SwapchainPolicy,
    ) -> Self {
        let extended_linear = config.color_space == wgpu::SurfaceColorSpace::ExtendedSrgbLinear;
        let pass = native_pass(&gpu.renderer, config.format, extended_linear, paper_white);
        let clear_color = window_clear(
            policy.options.clear_color,
            config.format,
            extended_linear,
            paper_white,
        );
        Self {
            pass,
            surface,
            config,
            clear_color,
            paper_white,
        }
    }
}

fn select_configuration(
    surface: &wgpu::Surface<'_>,
    gpu: &SharedGpuContext,
    size: [u32; 2],
    policy: SwapchainPolicy,
) -> Result<(wgpu::SurfaceConfiguration, f32), GpuError> {
    let caps = surface.get_capabilities(&gpu.adapter);
    let display = if matches!(policy.options.color, DisplayColor::Hdr { .. }) {
        surface.display_hdr_info(&gpu.adapter)
    } else {
        wgpu::DisplayHdrInfo::default()
    };
    config_from_capabilities_with_policy(
        &caps,
        size,
        gpu.device.limits().max_texture_dimension_2d,
        policy,
        &display,
    )
    .ok_or_else(|| gpu_error("window surface unsupported by shared adapter"))
}

pub(super) fn record_window_frame(
    renderer: &WgpuUiRenderer,
    state: &mut UiPassState,
    encoder: &mut wgpu::CommandEncoder,
    texture: &wgpu::Texture,
    clear_color: wgpu::Color,
    mut slots: impl for<'pass> FnMut(fret_wgpu::RenderSlotCall, &mut wgpu::RenderPass<'pass>),
) -> Result<(), fret_wgpu::RenderError> {
    let extent = [texture.width(), texture.height()];
    renderer.prepare_layers_with_slots(
        state,
        encoder,
        extent,
        fret_wgpu::BackdropSource::Clear(clear_color),
        &mut slots,
    )?;
    let view = texture.create_view(&Default::default());
    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view: &view,
            resolve_target: None,
            depth_slice: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(clear_color),
                store: wgpu::StoreOp::Store,
            },
        })],
        ..Default::default()
    });
    renderer.render_screen_with_slots(
        state,
        &mut fret_wgpu::UiRenderPass::new(&mut pass, extent),
        slots,
    )
}
