//! Capture the content below a floating screen overlay in paint order.

use wgpu::{LoadOp, TextureUsages as Usage};

use super::layers::{LayerPass, RecordTarget, attachment_extent, attachment_texture};
use super::{
    RenderError, TextureSamplerDesc, UiPassState, WgpuUiRenderer, ortho_projection, texture_binding,
};

/// The background below the first UI command, in the destination texture format.
#[derive(Debug, Clone, Copy)]
pub enum BackdropSource<'a> {
    Clear(wgpu::Color),
    /// The scene must already be encoded and use `COPY_SRC` at the attachment's pixel extent.
    Copy(&'a wgpu::Texture),
}

#[derive(Debug)]
struct Snapshot {
    texture: wgpu::Texture,
    binding: wgpu::BindGroup,
}

#[derive(Debug, Default)]
pub(super) struct BackdropState {
    scratch: Option<wgpu::Texture>,
    snapshots: Vec<Option<Snapshot>>,
    pub(super) ready: bool,
    pub(super) count: usize,
}

impl BackdropState {
    pub(super) fn resize(&mut self, count: usize) {
        self.count = count;
        self.snapshots.resize_with(count, || None);
        self.ready = false;
    }

    pub(super) fn binding(&self, index: usize) -> &wgpu::BindGroup {
        &self.snapshots[index]
            .as_ref()
            .expect("prepared backdrop")
            .binding
    }

    pub(super) fn snapshot(
        &mut self,
        renderer: &WgpuUiRenderer,
        index: usize,
        format: wgpu::TextureFormat,
        size: wgpu::Extent3d,
    ) -> wgpu::Texture {
        let slot = &mut self.snapshots[index];
        if slot
            .as_ref()
            .is_none_or(|slot| slot.texture.format() != format || slot.texture.size() != size)
        {
            let texture = attachment_texture(
                renderer,
                "Fret backdrop snapshot",
                format,
                size,
                Usage::COPY_DST | Usage::TEXTURE_BINDING,
            );
            let binding = texture_binding(
                &renderer.device,
                &renderer.textures_layout,
                &renderer.samplers[&TextureSamplerDesc::LINEAR],
                &texture.create_view(&Default::default()),
            );
            *slot = Some(Snapshot { texture, binding });
        }
        slot.as_ref().expect("allocated backdrop").texture.clone()
    }
}

impl WgpuUiRenderer {
    pub(super) fn prepare_root_backdrop(
        &self,
        state: &mut UiPassState,
        encoder: &mut wgpu::CommandEncoder,
        size: [u32; 2],
        source: BackdropSource<'_>,
    ) -> Result<(), RenderError> {
        let frame = state.prepared.as_ref().expect("prepared backdrop");
        let key = frame.signature.target;
        if key.sample_count() != 1
            || key.depth_format.is_some()
            || !key
                .color_format
                .guaranteed_format_features(self.device.features())
                .flags
                .contains(wgpu::TextureFormatFeatureFlags::FILTERABLE)
        {
            return Err(RenderError::UnsupportedBackdropTarget);
        }
        let (width, height) = frame.signature.logical_size;
        let target = RecordTarget::root(state, frame, size, ortho_projection(width, height));
        let extent = attachment_extent(size);
        if let BackdropSource::Copy(texture) = source
            && (texture.sample_count() != 1
                || texture.size() != extent
                || texture.format() != key.color_format
                || !texture.usage().contains(Usage::COPY_SRC))
        {
            return Err(RenderError::InvalidBackdropSource);
        }
        let scratch = &mut state.backdrop.as_mut().expect("backdrop state").scratch;
        if scratch
            .as_ref()
            .is_none_or(|texture| texture.format() != key.color_format || texture.size() != extent)
        {
            *scratch = Some(attachment_texture(
                self,
                "Fret backdrop capture",
                key.color_format,
                extent,
                Usage::RENDER_ATTACHMENT | Usage::COPY_SRC | Usage::COPY_DST,
            ));
        }
        let texture = scratch.as_ref().expect("allocated capture").clone();
        let load = match source {
            BackdropSource::Clear(color) => LoadOp::Clear(color),
            BackdropSource::Copy(scene) => {
                encoder.copy_texture_to_texture(
                    scene.as_image_copy(),
                    texture.as_image_copy(),
                    extent,
                );
                LoadOp::Load
            }
        };
        self.record_captures(
            state,
            encoder,
            LayerPass {
                target,
                texture: &texture,
                load,
                batches: 0..state.resources.len(),
                isolated: false,
            },
        );
        Ok(())
    }
}
