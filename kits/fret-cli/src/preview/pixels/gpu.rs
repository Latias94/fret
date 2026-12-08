use std::{sync::mpsc, time::Duration};

use fret_core::text::TextLayoutCache;
use fret_render::{Color, ColorTransfer, DrawCmd, DrawList, Rect, UiSurface};
use fret_tooling::oracle::warmed_upload_finding;
use fret_wgpu::{
    BackdropSource, FrameStats, PassTargetKey, UiPassState, UiRenderPass, WgpuUiRenderer,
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
    let row_bytes = width * 4;
    let alignment = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let stride = row_bytes.div_ceil(alignment) * alignment;
    let buffer_size = u64::from(stride) * u64::from(height);
    let limits = device.limits();
    if width.max(height) > limits.max_texture_dimension_2d || buffer_size > limits.max_buffer_size {
        return Err(format!("preview size {width}x{height} exceeds the GPU device limits").into());
    }

    let extent = wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };
    let validation = device.push_error_scope(wgpu::ErrorFilter::Validation);
    let target = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("Fret preview target"),
        size: extent,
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
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("Fret preview readback"),
        size: buffer_size,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        target.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(stride),
                rows_per_image: None,
            },
        },
        extent,
    );
    let submission = queue.submit([encoder.finish()]);
    let validation = validation.pop();
    let (send, receive) = mpsc::sync_channel(1);
    buffer.map_async(wgpu::MapMode::Read, .., move |result| {
        let _ = send.send(result);
    });
    let timeout = Duration::from_secs(10);
    device.poll(wgpu::PollType::Wait {
        submission_index: Some(submission),
        timeout: Some(timeout),
    })?;
    if let Some(error) = pollster::block_on(validation) {
        return Err(error.into());
    }
    receive.recv_timeout(timeout)??;
    let mapped = buffer.get_mapped_range(..)?;
    let mut bytes: Vec<_> = mapped
        .chunks_exact(stride as usize)
        .flat_map(|row| row[..row_bytes as usize].iter().copied())
        .collect();
    drop(mapped);
    buffer.unmap();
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
    for pixel in bytes.as_chunks_mut::<4>().0 {
        if (1..255).contains(&pixel[3]) {
            let color = Color::from_srgb8(pixel[0], pixel[1], pixel[2], pixel[3]);
            let straight = [color.r, color.g, color.b].map(|channel| srgb_byte(channel / color.a));
            pixel[..3].copy_from_slice(&straight);
        }
    }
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

fn srgb_byte(linear: f32) -> u8 {
    let linear = linear.clamp(0.0, 1.0);
    let encoded = if linear <= 0.003_130_8 {
        linear * 12.92
    } else {
        1.055 * linear.powf(1.0 / 2.4) - 0.055
    };
    (encoded * 255.0).round() as u8
}
