use fret_core::text::TextLayoutCache;
use fret_render::{Color, ColorTransfer, DrawCmd, DrawList, Rect, UiSurface};
use fret_tooling::oracle::warmed_upload_finding;
use fret_wgpu::{
    BackdropSource, FrameStats, PassTargetKey, ReadbackError, Rgba8Readback, UiPassState,
    UiRenderPass, WgpuUiRenderer,
};

use super::super::metrics::{GpuAdapter, WorkCounts, WorkStage};
use super::{CliResult, PIXEL_PHASE, PreviewReport};

const TARGET: PassTargetKey = PassTargetKey::new(wgpu::TextureFormat::Rgba8UnormSrgb);

pub(super) fn rasterize(
    report: &mut PreviewReport,
    surface: UiSurface,
    list: &mut DrawList,
    text: &TextLayoutCache,
    settled: bool,
) -> CliResult<Vec<u8>> {
    skip_host_draws(report, list);
    let instance = wgpu::Instance::default();
    let adapter = pollster::block_on(instance.request_adapter(&Default::default()))?;
    if let Some(metrics) = &mut report.metrics {
        let info = adapter.get_info();
        metrics.gpu_adapter = Some(GpuAdapter {
            name: info.name,
            backend: format!("{:?}", info.backend),
            device_type: format!("{:?}", info.device_type),
        });
    }
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default()))?;
    let [width, height] = report.fixture.pixel_size;
    let readback = match Rgba8Readback::new([width, height], &device.limits()) {
        Err(ReadbackError::Size(_)) => {
            return Err(
                format!("preview size {width}x{height} exceeds the GPU device limits").into(),
            );
        }
        readback => readback?,
    };

    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("Fret preview target"),
        size: readback.extent(),
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: TARGET.color_format(),
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = target.create_view(&Default::default());
    let mut renderer = WgpuUiRenderer::new(&device, &adapter)?;
    let mut state = renderer.create_pass_state();
    state.set_glyph_display_transfer(ColorTransfer::Srgb);
    let initial =
        renderer.prepare_with_resolver(&mut state, &queue, list, TARGET, surface, text)?;
    let mut encoder = device.create_command_encoder(&Default::default());
    record_frame(&renderer, &mut state, &mut encoder, &view, [width, height])?;
    let warmed = if settled && report.metrics.is_some() {
        queue.submit([encoder.finish()]);
        let stats =
            renderer.prepare_with_resolver(&mut state, &queue, list, TARGET, surface, text)?;
        encoder = device.create_command_encoder(&Default::default());
        record_frame(&renderer, &mut state, &mut encoder, &view, [width, height])?;
        Some(stats)
    } else {
        None
    };
    let bytes = readback.read(&device, &queue, encoder, &target);
    // Prefer the captured validation error if submission also failed the readback.
    if let Some(error) = pollster::block_on(validation.pop()) {
        return Err(error.into());
    }
    let mut bytes = bytes?;
    if let Some(metrics) = &mut report.metrics {
        metrics.push_work(WorkStage::Rasterize, render_work(initial));
        if let Some(stats) = warmed {
            let work = render_work(stats);
            metrics.warmed_upload_bytes = work.uploaded_bytes;
            metrics.push_work(WorkStage::WarmedRasterize, work);
            report.record_oracle(warmed_upload_finding(
                stats.instance_upload_bytes,
                stats.atlas_upload_bytes,
            ));
        }
    }
    unpremultiply_srgb(&mut bytes);
    Ok(bytes)
}

fn record_frame(
    renderer: &WgpuUiRenderer,
    state: &mut UiPassState,
    encoder: &mut wgpu::CommandEncoder,
    view: &wgpu::TextureView,
    size: [u32; 2],
) -> CliResult<()> {
    renderer.prepare_layers(
        state,
        encoder,
        size,
        BackdropSource::Clear(wgpu::Color::TRANSPARENT),
    )?;
    let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
            view,
            depth_slice: None,
            resolve_target: None,
            ops: wgpu::Operations {
                load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                store: wgpu::StoreOp::Store,
            },
        })],
        ..Default::default()
    });
    renderer.render_screen(state, &mut UiRenderPass::new(&mut pass, size))?;
    Ok(())
}

fn render_work(stats: FrameStats) -> WorkCounts {
    WorkCounts {
        draw_calls: Some(stats.draw_calls),
        uploaded_bytes: Some(stats.instance_upload_bytes + stats.atlas_upload_bytes),
        ..WorkCounts::default()
    }
}

fn skip_host_draws(report: &mut PreviewReport, list: &mut DrawList) {
    for command in list.commands_mut() {
        let (kind, resource) = match *command {
            DrawCmd::RenderSlot { id, .. } => ("render_slot", id.to_string()),
            DrawCmd::CustomMaterial { material, .. } => ("material", material.0.to_string()),
            DrawCmd::Sprite { texture, .. } | DrawCmd::ExternalTexture { texture, .. } => {
                ("texture", texture.0.to_string())
            }
            _ => continue,
        };
        if !report
            .coverage
            .iter()
            .any(|limit| limit.kind == kind && limit.resource == resource)
        {
            report.limit(PIXEL_PHASE, kind, resource, None);
        }
        // Preserve the original clip and compositing scopes and the other command payloads.
        *command = DrawCmd::SdfQuad {
            bounds: Rect::default(),
            fill: Color::TRANSPARENT,
            border_width: Default::default(),
            paint: None,
            opacity: 0.0,
        };
    }
}

fn unpremultiply_srgb(bytes: &mut [u8]) {
    for pixel in bytes.as_chunks_mut::<4>().0 {
        if (1..255).contains(&pixel[3]) {
            let color = Color::from_srgb8(pixel[0], pixel[1], pixel[2], pixel[3]);
            let straight = [color.r, color.g, color.b].map(|channel| srgb_byte(channel / color.a));
            pixel[..3].copy_from_slice(&straight);
        }
    }
}

fn srgb_byte(linear: f32) -> u8 {
    let linear = linear.clamp(0.0, 1.0);
    let encoded = if linear <= 0.003_130_8 {
        linear * 12.92
    } else {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    };
    (encoded * 255.0).round() as u8
}

#[cfg(test)]
mod tests {
    use super::unpremultiply_srgb;

    #[test]
    fn preview_export_unpremultiplies_only_partial_alpha_in_linear_light() {
        let mut bytes = [
            [188, 137, 0, 128],
            [0, 137, 99, 64],
            [20, 30, 40, 0],
            [11, 22, 33, 255],
        ];
        unpremultiply_srgb(bytes.as_flattened_mut());
        assert_eq!(
            bytes,
            [
                [255, 187, 0, 128],
                [0, 255, 187, 64],
                [20, 30, 40, 0],
                [11, 22, 33, 255]
            ]
        );
    }
}
