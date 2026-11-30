//! Optional pre-pass for screen overlays sampling the preceding scene and UI.

use super::{
    BatchResources, RenderError, TextureSamplerDesc, UiPassState, WgpuUiRenderer, ortho_projection,
    texture_binding,
};

/// The background below the first UI command, in the destination texture format.
#[derive(Debug, Clone, Copy)]
pub enum BackdropSource<'a> {
    Clear(wgpu::Color),
    /// The scene must already be encoded and use `COPY_SRC` at the pass's pixel extent.
    Copy(&'a wgpu::Texture),
}

#[derive(Debug)]
pub(super) struct Snapshot {
    texture: wgpu::Texture,
    pub(super) binding: wgpu::BindGroup,
}

#[derive(Debug, Default)]
pub(super) struct BackdropState {
    extent: Option<(wgpu::TextureFormat, wgpu::Extent3d)>,
    scratch: Option<wgpu::Texture>,
    pub(super) snapshots: Vec<Snapshot>,
    pub(super) ready: bool,
    pub(super) count: usize,
}

impl BackdropState {
    pub(super) fn resize(&mut self, count: usize) {
        self.count = count;
        self.snapshots.truncate(count);
        self.ready = false;
    }

    fn allocate(
        &mut self,
        renderer: &WgpuUiRenderer,
        format: wgpu::TextureFormat,
        extent: wgpu::Extent3d,
    ) {
        let texture = |label, usage| {
            renderer.device.create_texture(&wgpu::TextureDescriptor {
                label: Some(label),
                size: extent,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format,
                usage,
                view_formats: &[],
            })
        };
        if self.extent != Some((format, extent)) {
            self.extent = Some((format, extent));
            self.snapshots.clear();
            self.scratch = Some(texture(
                "Fret backdrop capture",
                wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::COPY_SRC
                    | wgpu::TextureUsages::COPY_DST,
            ));
        }
        while self.snapshots.len() < self.count {
            let texture = texture(
                "Fret backdrop snapshot",
                wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::TEXTURE_BINDING,
            );
            let binding = texture_binding(
                &renderer.device,
                &renderer.textures_layout,
                &renderer.samplers[&TextureSamplerDesc::LINEAR],
                &texture.create_view(&Default::default()),
            );
            self.snapshots.push(Snapshot { texture, binding });
        }
    }
}

impl WgpuUiRenderer {
    /// Captures the background at each floating overlay in paint order. Encode after any scene
    /// producer and before the main UI pass, in the same submission. This is a no-op without an
    /// authored screen backdrop. Use an opaque background for glass compositing.
    pub fn prepare_backdrop(
        &self,
        state: &mut UiPassState,
        encoder: &mut wgpu::CommandEncoder,
        source: BackdropSource<'_>,
    ) -> Result<(), RenderError> {
        use wgpu::{LoadOp, TextureUsages as U};
        let (Some(backdrop), Some(frame)) = (&mut state.backdrop, &state.prepared) else {
            return Ok(());
        };
        if !std::sync::Arc::ptr_eq(&self.id, &state.renderer_id) {
            return Err(RenderError::ForeignPassState);
        }
        let target = frame.signature.target;
        if target.sample_count() != 1
            || target.depth_format.is_some()
            || !target
                .color_format
                .guaranteed_format_features(self.device.features())
                .flags
                .contains(wgpu::TextureFormatFeatureFlags::FILTERABLE)
        {
            return Err(RenderError::UnsupportedBackdropTarget);
        }
        let [width, height] = frame.pixel_extent;
        let limit = self.device.limits().max_texture_dimension_2d;
        if width == 0 || height == 0 || width > limit || height > limit {
            return Err(RenderError::InvalidSurface);
        }
        let extent = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        if let BackdropSource::Copy(texture) = source
            && (texture.sample_count() != 1
                || texture.size() != extent
                || texture.format() != target.color_format
                || !texture.usage().contains(U::COPY_SRC))
        {
            return Err(RenderError::InvalidBackdropSource);
        }
        backdrop.allocate(self, target.color_format, extent);
        let backdrop = state.backdrop.as_ref().expect("allocated backdrop");
        let scratch = backdrop
            .scratch
            .as_ref()
            .expect("allocated backdrop scratch");
        let view = scratch.create_view(&Default::default());
        let mut load = match source {
            BackdropSource::Clear(color) => LoadOp::Clear(color),
            BackdropSource::Copy(texture) => {
                encoder.copy_texture_to_texture(
                    texture.as_image_copy(),
                    scratch.as_image_copy(),
                    extent,
                );
                LoadOp::Load
            }
        };
        let (width, height) = frame.signature.logical_size;
        let projection = ortho_projection(width, height);
        let mut start = 0;
        for (index, resources) in state.resources.iter().enumerate() {
            let BatchResources::Backdrop(snapshot) = *resources else {
                continue;
            };
            {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("Fret backdrop prefix"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: &view,
                        depth_slice: None,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load,
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    ..Default::default()
                });
                self.record_batches(state, &mut pass, projection, start..index);
            }
            encoder.copy_texture_to_texture(
                scratch.as_image_copy(),
                backdrop.snapshots[snapshot].texture.as_image_copy(),
                extent,
            );
            load = LoadOp::Load;
            start = index;
        }
        state.backdrop.as_mut().expect("prepared backdrops").ready = true;
        Ok(())
    }
}
