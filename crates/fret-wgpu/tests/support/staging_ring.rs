use std::time::{Duration, Instant};

use fret_render::{
    Color, DrawList, GradientRomTemplate, Icon, IconPath, IconStyle, PaintInkRef, PaintTemplateId,
    PaintThemeContextId, Rect, font_resolver,
};
use fret_wgpu::{
    AsyncReadbackQueue, FrameRingUpload, ReadbackError, RenderError, StagingRing, UiRenderPass,
    WgpuUiRenderer, submit_checked,
};

use super::{
    SIDE, SURFACE, TARGET, at, headless_gpu, positioned_glyph, projection, read_pixels,
    record_pixels, regular_font, render_pixels, texture,
};

#[test]
fn ring_uploads_odd_r8_and_rgba8_rows_from_nonzero_offsets() {
    let (adapter, device, queue) = headless_gpu();
    eprintln!("Wave G1 staging adapter: {:?}", adapter.get_info());
    let mut ring = StagingRing::new(&device);
    let mut encoder = device.create_command_encoder(&Default::default());
    ring.begin_frame().unwrap();
    let mut checks = Vec::new();
    for (format, bpp, height) in [
        (wgpu::TextureFormat::R8Unorm, 1, 3),
        (wgpu::TextureFormat::Rgba8UnormSrgb, 4, 3),
        (wgpu::TextureFormat::Rgba8UnormSrgb, 4, 257),
    ] {
        let tile = texture(
            &device,
            7,
            height,
            format,
            wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
        );
        let texels: Vec<u8> = (0..7 * height * bpp)
            .map(|index| (index * 7 + 29) as u8)
            .collect();
        ring.copy_texture(&mut encoder, tile.as_image_copy(), tile.size(), &texels)
            .unwrap();
        let readback = device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: u64::from(height) * 512,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            tile.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(512),
                    rows_per_image: None,
                },
            },
            tile.size(),
        );
        checks.push((readback, texels, 7 * bpp as usize));
    }
    assert_eq!(ring.resident_chunks(), 1);
    ring.finish(&mut encoder).unwrap();
    let submission = queue.submit([encoder.finish()]);
    for (buffer, expected, row_bytes) in checks {
        let actual: Vec<u8> = read_pixels(&device, submission.clone(), &buffer);
        for (row, expected) in actual
            .as_chunks::<512>()
            .0
            .iter()
            .zip(expected.chunks_exact(row_bytes))
        {
            assert_eq!(&row[..row_bytes], expected);
        }
    }
    ring.recall().unwrap();
    assert_eq!(ring.resident_chunks(), 1);
}

#[test]
fn abandoned_and_rejected_ring_prepares_reupload_indexed_paint_and_both_atlas_formats() {
    let (adapter, device, queue) = headless_gpu();
    let mut renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut ring = StagingRing::new(&device);
    let mut state = renderer.create_pass_state();
    let mut list = DrawList::new();
    let template = GradientRomTemplate {
        kind: 0,
        flags: 1,
        stop_count: 2,
        angle_or_from_rad: 1.0,
        center: [0.5; 2],
        stops_ink: std::array::from_fn(|index| PaintInkRef(index as u32)),
        stops_pos: [0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 0.0],
    };
    let row = list
        .paint_payloads_mut()
        .resolve_gradient(
            PaintTemplateId(0),
            PaintThemeContextId(0),
            &template,
            |_, ink| {
                if ink.0 == 0 {
                    [0.0, 1.0, 0.0, 1.0]
                } else {
                    [0.0, 0.0, 1.0, 1.0]
                }
            },
        )
        .unwrap();
    list.push_gradient_quad(
        Rect::new(0.0, 0.0, 128.0, 32.0),
        row,
        Default::default(),
        1.0,
        Default::default(),
    );
    let icon = Icon::new([IconPath::new("M0 0H24V24H0Z", IconStyle::Fill)]);
    list.push_icon(&icon, Rect::new(8.0, 50.0, 23.0, 23.0), super::RED);
    let emoji = font_test_data::CBDT;
    list.push_glyph_run(
        &[positioned_glyph(emoji, '😀', 39, 50.0, 103.0)],
        Color::WHITE,
    );
    let fonts = font_resolver(|_| Some(regular_font(emoji)));

    let mut initial_atlas_bytes = 0;
    for attempt in 0..3 {
        let destroyed = texture(
            &device,
            1,
            1,
            TARGET.color_format(),
            wgpu::TextureUsages::COPY_DST,
        );
        let mut upload = device.create_command_encoder(&Default::default());
        ring.begin_frame().unwrap();
        let token = renderer
            .prepare_with_ring(
                &mut state,
                &list,
                TARGET,
                SURFACE,
                &fonts,
                FrameRingUpload {
                    encoder: &mut upload,
                    ring: &mut ring,
                },
            )
            .unwrap();
        let stats = token.stats();
        assert_eq!(stats.glyph_instances, 2);
        assert!(stats.instance_upload_bytes > 176);
        if attempt == 0 {
            assert!(stats.atlas_upload_bytes > 25 * 25);
            initial_atlas_bytes = stats.atlas_upload_bytes;
            drop(token);
            drop(upload);
            ring.abort_unsubmitted();
            let mut probe = device.create_command_encoder(&Default::default());
            let _ = record_pixels(&device, &mut probe, TARGET, None, |pass| {
                assert!(matches!(
                    renderer.render_screen(&state, &mut UiRenderPass::new(pass, [SIDE; 2])),
                    Err(RenderError::StagingUploadNotSubmitted)
                ));
            });
        } else {
            assert_eq!(stats.atlas_rasterizations, 0);
            assert_eq!(stats.atlas_upload_bytes, initial_atlas_bytes);
            if attempt == 1 {
                ring.copy_texture(
                    &mut upload,
                    destroyed.as_image_copy(),
                    destroyed.size(),
                    &[0; 4],
                )
                .unwrap();
                destroyed.destroy();
                ring.finish(&mut upload).unwrap();
                assert!(pollster::block_on(submit_checked(&device, &queue, upload)).is_err());
                token.abort();
            } else {
                ring.finish(&mut upload).unwrap();
                pollster::block_on(submit_checked(&device, &queue, upload)).unwrap();
                token.confirm_submitted();
            }
            ring.recall().unwrap();
        }
    }

    let staged = render_pixels(
        &device,
        &queue,
        &renderer,
        &state,
        [projection()],
        (TARGET, None),
    );
    assert_eq!(at(&staged, 19, 62), [255, 0, 0, 255]);
    assert!(at(&staged, 65, 16)[1..3].iter().any(|&value| value > 32));
    let mut reference_renderer = WgpuUiRenderer::new(&device, &adapter).unwrap();
    let mut reference_state = reference_renderer.create_pass_state();
    reference_renderer
        .prepare_with_resolver(&mut reference_state, &queue, &list, TARGET, SURFACE, &fonts)
        .unwrap();
    let expected = render_pixels(
        &device,
        &queue,
        &reference_renderer,
        &reference_state,
        [projection()],
        (TARGET, None),
    );
    assert_eq!(staged, expected);
    let mut upload = device.create_command_encoder(&Default::default());
    ring.begin_frame().unwrap();
    let token = renderer
        .prepare_with_ring(
            &mut state,
            &list,
            TARGET,
            SURFACE,
            &fonts,
            FrameRingUpload {
                encoder: &mut upload,
                ring: &mut ring,
            },
        )
        .unwrap();
    super::assert_no_upload(token.stats());
    ring.finish(&mut upload).unwrap();
    token.submitted(&queue.submit([upload.finish()]));
}

#[test]
fn async_readback_preserves_odd_rows_and_reuses_slots() {
    let (_, device, queue) = headless_gpu();
    let mut copies = AsyncReadbackQueue::new(2);
    let mut ring = StagingRing::new(&device);
    for width in [7, 3, 5] {
        let mut encoder = device.create_command_encoder(&Default::default());
        let target = texture(
            &device,
            width,
            3,
            wgpu::TextureFormat::Rgba8UnormSrgb,
            wgpu::TextureUsages::COPY_DST | wgpu::TextureUsages::COPY_SRC,
        );
        let expected: Vec<u8> = (0..width * 12)
            .map(|index| (index * 19 + width) as u8)
            .collect();
        ring.begin_frame().unwrap();
        ring.copy_texture(
            &mut encoder,
            target.as_image_copy(),
            target.size(),
            &expected,
        )
        .unwrap();
        let id = copies
            .enqueue_copy(&device, &mut encoder, &target, [width, 3])
            .unwrap();
        assert!(copies.try_take().is_none());
        ring.finish(&mut encoder).unwrap();
        queue.submit([encoder.finish()]);
        assert!(copies.confirm_submitted(id));

        let deadline = Instant::now() + Duration::from_secs(5);
        loop {
            copies.poll_ready(&device).unwrap();
            if let Some((ticket, result)) = copies.try_take() {
                assert_eq!(ticket, id);
                assert_eq!(result.unwrap(), expected);
                break;
            }
            assert!(Instant::now() < deadline, "asynchronous readback timed out");
            std::thread::yield_now();
        }
    }
}

#[test]
fn a_rejected_copy_cannot_publish_the_previous_pixels_of_a_reused_slot() {
    let (_, device, queue) = headless_gpu();
    let mut copies = AsyncReadbackQueue::new(1);
    for (channel, reject) in [(89, false), (4, true), (53, false)] {
        let target = texture(
            &device,
            3,
            2,
            wgpu::TextureFormat::Rgba8Unorm,
            wgpu::TextureUsages::COPY_SRC | wgpu::TextureUsages::COPY_DST,
        );
        let expected = [channel; 24];
        super::put(&queue, &target, &expected);
        queue.submit([]);
        let mut encoder = device.create_command_encoder(&Default::default());
        let ticket = copies
            .enqueue_copy(&device, &mut encoder, &target, [3, 2])
            .unwrap();
        if reject {
            target.destroy();
        }
        let accepted = pollster::block_on(submit_checked(&device, &queue, encoder));
        assert_eq!(accepted.is_err(), reject);
        assert_eq!(copies.poll_ready(&device).unwrap(), 0);
        assert!(copies.try_take().is_none());
        if reject {
            assert!(copies.reject_submission(ticket));
            assert!(
                matches!(copies.try_take(), Some((found, Err(ReadbackError::SubmissionRejected))) if found == ticket)
            );
        } else {
            assert!(copies.confirm_submitted(ticket));
            device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
            assert_eq!(copies.ready_count(), 1);
            let (found, pixels) = copies.try_take().unwrap();
            assert_eq!(found, ticket);
            assert_eq!(pixels.unwrap(), expected);
        }
    }
}
