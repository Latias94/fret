use fret_render::{DrawList, FontResolver, Rect, SurfaceMapping};
use fret_wgpu::{
    FrameStats, PassTargetKey, RenderError, UiPassState, UiRenderPass, WgpuUiRenderer,
};

/// Physical camera geometry and display calibration for a screen-space Fret surface.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct BevyViewport {
    /// Width and height of the attachment view being rendered, in pixels.
    pub attachment_size: [u32; 2],
    /// Physical content rectangle within the attachment.
    pub content: Rect,
    /// Host DPI scale for surface queries.
    pub dpi: f32,
    /// Physical pixels per logical Fret pixel.
    pub scale: f32,
    /// Insets from the attachment edges, in left, right, top, bottom order.
    pub safe_insets: [f32; 4],
    /// Linear attachment units per SDR paper white.
    pub sdr_white_scale: f32,
    /// Display peak divided by SDR paper white.
    pub hdr_headroom: f32,
}

impl BevyViewport {
    /// Uses the full attachment at the given DPI and UI scale, with unit paper white and headroom.
    pub fn new(attachment_size: [u32; 2], scale: f32) -> Self {
        let [width, height] = attachment_size.map(|extent| extent as f32);
        Self {
            attachment_size,
            content: Rect::new(0.0, 0.0, width, height),
            dpi: scale,
            scale,
            safe_insets: [0.0; 4],
            sdr_white_scale: 1.0,
            hdr_headroom: 1.0,
        }
    }

    /// Projects the camera geometry and HDR calibration into Fret's shared coordinate system.
    pub fn mapping(self) -> SurfaceMapping {
        let Self {
            attachment_size,
            content,
            dpi,
            scale,
            safe_insets,
            sdr_white_scale,
            hdr_headroom,
        } = self;
        SurfaceMapping::new(
            attachment_size.map(|extent| extent as f32),
            content,
            dpi,
            scale,
            safe_insets,
        )
        .with_hdr_calibration(sdr_white_scale, hdr_headroom)
    }
}

/// The validated pipeline key and surface mapping of a caller-owned view.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BevyViewTarget {
    key: PassTargetKey,
    mapping: SurfaceMapping,
    attachment_size: [u32; 2],
}

impl BevyViewTarget {
    /// Returns the key used for preparation and compatible custom pipelines.
    pub fn key(self) -> PassTargetKey {
        self.key
    }

    /// Returns the mapping to use for layout, paint extraction and pointer routing.
    pub fn mapping(self) -> SurfaceMapping {
        self.mapping
    }

    /// Returns the physical size to use for pass setup and layer prepasses.
    pub fn attachment_size(self) -> [u32; 2] {
        self.attachment_size
    }

    /// Borrows the caller's active pass. Use one wrapper for all Fret draws in the pass.
    /// The hardware viewport should cover the attachment because mapped paint carries the
    /// content offset and clip. Describe any already-set scissor with `with_scissor`.
    pub fn wrap_pass<'pass, 'encoder>(
        self,
        pass: &'pass mut wgpu::RenderPass<'encoder>,
    ) -> UiRenderPass<'pass, 'encoder> {
        UiRenderPass::new(pass, self.attachment_size)
    }
}

/// A renderer and queue shared by the Fret views of one Bevy render device.
#[derive(Debug)]
pub struct FretBevyBridge {
    renderer: WgpuUiRenderer,
    queue: wgpu::Queue,
}

impl FretBevyBridge {
    /// Uses the caller's existing device and queue. Pass the adapter that created the device.
    pub fn new(
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        adapter: &wgpu::Adapter,
    ) -> Result<Self, RenderError> {
        Ok(Self {
            renderer: WgpuUiRenderer::new(device, adapter)?,
            queue: queue.clone(),
        })
    }

    /// Gives access to shared capabilities, the layer prepass and custom recording paths.
    pub fn renderer(&self) -> &WgpuUiRenderer {
        &self.renderer
    }

    /// Gives access to shared texture and material registration and renderer settings.
    pub fn renderer_mut(&mut self) -> &mut WgpuUiRenderer {
        &mut self.renderer
    }

    /// Allocates reusable state for one independently prepared view.
    pub fn create_pass_state(&self) -> UiPassState {
        self.renderer.create_pass_state()
    }

    /// Builds a target from the active color view and its camera geometry.
    ///
    /// Supply the actual attachment view format and optional depth/stencil state in `key`.
    /// The sample count comes from `color_view`, which is the color attachment's `view`
    /// field. The caller owns the resolve target, load/store ops and pass descriptor.
    pub fn view_target(
        &self,
        color_view: &wgpu::TextureView,
        key: PassTargetKey,
        viewport: BevyViewport,
    ) -> Result<BevyViewTarget, RenderError> {
        let attachment_size = viewport.attachment_size;
        let [width, height] = attachment_size;
        let texture = color_view.texture();
        if !(1..=texture.width()).contains(&width) || !(1..=texture.height()).contains(&height) {
            return Err(RenderError::InvalidAttachmentExtent);
        }
        let mapping = viewport.mapping();
        if !mapping
            .logical_size()
            .into_iter()
            .all(|size| size.is_finite() && size > 0.0)
        {
            return Err(RenderError::InvalidSurface);
        }
        let key = key.with_sample_count(texture.sample_count(), &self.renderer)?;
        Ok(BevyViewTarget {
            key,
            mapping,
            attachment_size,
        })
    }

    /// Prepares screen-space draws and applies this view's HDR calibration on success.
    /// Extract the list using the target mapping and supply the matching font resolver.
    /// Submit all previous draws from this state before preparing it again.
    pub fn prepare(
        &mut self,
        state: &mut UiPassState,
        draw_list: &DrawList,
        target: BevyViewTarget,
        fonts: &impl FontResolver,
    ) -> Result<FrameStats, RenderError> {
        let stats = self.renderer.prepare_with_resolver(
            state,
            &self.queue,
            draw_list,
            target.key,
            target.mapping.render_surface(),
            fonts,
        )?;
        state.set_surface_calibration(target.mapping);
        Ok(stats)
    }

    /// Records prepared draws into the caller's pass. The caller submits its encoder.
    pub fn record(
        &self,
        state: &UiPassState,
        pass: &mut UiRenderPass<'_, '_>,
    ) -> Result<(), RenderError> {
        self.renderer.render_screen(state, pass)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn camera_viewport_maps_input_and_rendering_with_the_same_calibration() {
        let mut viewport = BevyViewport::new([160, 100], 2.0);
        viewport.content = Rect::new(20.0, 10.0, 120.0, 80.0);
        viewport.dpi = 1.5;
        viewport.safe_insets = [24.0, 24.0, 16.0, 12.0];
        viewport.sdr_white_scale = 2.0;
        viewport.hdr_headroom = 4.0;

        let mapping = viewport.mapping();
        assert_eq!(mapping.logical_size(), [60.0, 40.0]);
        assert_eq!(mapping.dpi(), 1.5);
        assert_eq!(mapping.logical_safe_insets(), [2.0, 2.0, 3.0, 1.0]);
        assert_eq!(mapping.hit_point([40.0, 22.0]), Some([10.0, 6.0]));
        assert_eq!(mapping.hit_point([140.0, 22.0]), None);
        assert_eq!(mapping.physical_point([10.0, 6.0]), [40.0, 22.0]);
        assert_eq!(mapping.render_surface().logical_size(), (80.0, 50.0));
        assert_eq!(
            (mapping.sdr_white_scale(), mapping.hdr_headroom()),
            (2.0, 4.0)
        );
    }
}
