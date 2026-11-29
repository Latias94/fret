//! Offscreen `Rgba8UnormSrgb` rendering, PNG fixtures, and pixel comparison.

use std::{
    env,
    ffi::OsStr,
    fs::{self, File},
    io::{BufReader, BufWriter},
    path::{Path, PathBuf},
    process,
    sync::mpsc,
    time::Duration,
};

use fret_render::UiSurface;
use fret_wgpu::{FrameStats, PassTargetKey, WgpuUiRenderer, atlas::FontSource, ortho_projection};
use thiserror::Error;

use crate::FretTester;

#[derive(Debug, Error)]
pub enum GoldenError {
    #[error(transparent)]
    Adapter(#[from] wgpu::RequestAdapterError),
    #[error(transparent)]
    Device(#[from] wgpu::RequestDeviceError),
    #[error(transparent)]
    Prepare(#[from] fret_wgpu::RenderError),
    #[error(transparent)]
    Poll(#[from] wgpu::PollError),
    #[error(transparent)]
    Map(#[from] wgpu::BufferAsyncError),
    #[error(transparent)]
    Callback(#[from] mpsc::RecvTimeoutError),
    #[error(transparent)]
    ReadPixels(#[from] wgpu::MapRangeError),
    #[error(transparent)]
    Io(#[from] std::io::Error),
    #[error(transparent)]
    Decode(#[from] png::DecodingError),
    #[error(transparent)]
    Encode(#[from] png::EncodingError),
    #[error("invalid offscreen size {0:?}")]
    Size([u32; 2]),
    #[error("expected an 8-bit sRGB RGBA PNG fixture")]
    Format,
    #[error(
        "fixture {fixture:?} differs from the capture ({expected:?} vs {actual:?}, {pixels} differing pixels). See {diagnostics:?}"
    )]
    Difference {
        fixture: PathBuf,
        expected: [u32; 2],
        actual: [u32; 2],
        pixels: usize,
        diagnostics: PathBuf,
    },
}

#[derive(Debug, Clone, Copy, Default)]
pub struct GoldenTolerance {
    /// A pixel differs if any of its four channels exceeds this byte delta.
    pub max_channel_delta: u8,
    pub max_differing_pixels: usize,
}

#[derive(Debug, PartialEq, Eq)]
pub struct RgbaImage {
    size: [u32; 2],
    bytes: Vec<u8>,
}

impl RgbaImage {
    pub fn size(&self) -> [u32; 2] {
        self.size
    }
    pub fn bytes(&self) -> &[u8] {
        &self.bytes
    }

    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        let [width, height] = self.size;
        if x >= width || y >= height {
            return None;
        }
        let start = (y as usize * width as usize + x as usize) * 4;
        self.bytes.get(start..start + 4)?.try_into().ok()
    }

    pub fn read_png(path: &Path) -> Result<Self, GoldenError> {
        let mut reader = png::Decoder::new(BufReader::new(File::open(path)?)).read_info()?;
        if reader.info().srgb.is_none() {
            return Err(GoldenError::Format);
        }
        let mut bytes = vec![0; reader.output_buffer_size().ok_or(GoldenError::Format)?];
        let info = reader.next_frame(&mut bytes)?;
        if (info.color_type, info.bit_depth) != (png::ColorType::Rgba, png::BitDepth::Eight) {
            return Err(GoldenError::Format);
        }
        bytes.truncate(info.buffer_size());
        Ok(Self {
            size: [info.width, info.height],
            bytes,
        })
    }

    fn write_png(&self, output: File) -> Result<(), GoldenError> {
        let [width, height] = self.size;
        let mut encoder = png::Encoder::new(BufWriter::new(output), width, height);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_source_srgb(png::SrgbRenderingIntent::RelativeColorimetric);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&self.bytes)?;
        writer.finish()?;
        Ok(())
    }
}

#[derive(Debug)]
pub struct Capture {
    pub image: RgbaImage,
    pub stats: FrameStats,
}

/// Reuses one device and renderer across fixture captures.
#[derive(Debug)]
pub struct GoldenRenderer {
    device: wgpu::Device,
    queue: wgpu::Queue,
    renderer: WgpuUiRenderer,
}

impl GoldenRenderer {
    pub fn new() -> Result<Self, GoldenError> {
        let instance = wgpu::Instance::default();
        let adapter = pollster::block_on(instance.request_adapter(&Default::default()))?;
        let (device, queue) = pollster::block_on(adapter.request_device(&Default::default()))?;
        let renderer = WgpuUiRenderer::new(&device);
        Ok(Self {
            device,
            queue,
            renderer,
        })
    }

    pub fn capture(&mut self, tester: &FretTester, size: [u32; 2]) -> Result<Capture, GoldenError> {
        let [width, height] = size;
        let limits = self.device.limits();
        if size
            .into_iter()
            .any(|n| n == 0 || n > limits.max_texture_dimension_2d)
        {
            return Err(GoldenError::Size(size));
        }
        let row_bytes = width * 4;
        let alignment = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let stride = row_bytes.div_ceil(alignment) * alignment;
        let buffer_size = u64::from(stride) * u64::from(height);
        if buffer_size > limits.max_buffer_size {
            return Err(GoldenError::Size(size));
        }
        let (width_px, height_px) = (width as f32, height as f32);
        let surface = UiSurface::Offscreen {
            width: width_px,
            height: height_px,
            scale_factor: 1.0,
        };
        let key = PassTargetKey {
            color_format: wgpu::TextureFormat::Rgba8UnormSrgb,
            depth_format: None,
            sample_count: 1,
        };
        let extent = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let target = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Fret golden target"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: key.color_format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = target.create_view(&Default::default());
        let mut state = self.renderer.create_pass_state();
        let stats = self.renderer.prepare_with_fonts(
            &mut state,
            &self.queue,
            tester.draw_list(),
            key,
            surface,
            |id| {
                tester.text.font(id).map(|font| FontSource {
                    data: font.face.data.data(),
                    index: font.face.index,
                    normalized_coords: &font.normalized_coords,
                    embolden: font.synthesis.embolden(),
                    skew_degrees: font.synthesis.skew(),
                })
            },
        )?;
        let mut encoder = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            self.renderer
                .render(&state, &mut pass, ortho_projection(width_px, height_px));
        }
        let readback = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Fret golden readback"),
            size: buffer_size,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        encoder.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: None,
                },
            },
            extent,
        );
        let submission = self.queue.submit([encoder.finish()]);
        let (send, receive) = mpsc::sync_channel(1);
        readback.map_async(wgpu::MapMode::Read, .., move |result| {
            let _ = send.send(result);
        });
        let timeout = Duration::from_secs(10);
        self.device.poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(timeout),
        })?;
        receive.recv_timeout(timeout)??;
        let mapped = readback.get_mapped_range(..)?;
        let bytes = mapped
            .chunks_exact(stride as usize)
            .flat_map(|row| &row[..row_bytes as usize])
            .copied()
            .collect();
        drop(mapped);
        readback.unmap();
        Ok(Capture {
            image: RgbaImage { size, bytes },
            stats,
        })
    }
}

/// Checks a fixture. `FRET_UPDATE_GOLDENS=1` explicitly replaces it using an atomic rename.
pub fn match_golden(
    path: &Path,
    actual: &RgbaImage,
    tolerance: GoldenTolerance,
) -> Result<(), GoldenError> {
    if env::var_os("FRET_UPDATE_GOLDENS").as_deref() == Some(OsStr::new("1")) {
        if let Some(parent) = path
            .parent()
            .filter(|parent| !parent.as_os_str().is_empty())
        {
            fs::create_dir_all(parent)?;
        }
        let draft = path.with_extension(format!("png.{}.tmp", process::id()));
        let output = File::create_new(&draft)?;
        let result = actual
            .write_png(output)
            .and_then(|()| Ok(fs::rename(&draft, path)?));
        if result.is_err() {
            let _ = fs::remove_file(draft);
        }
        return result;
    }
    let expected = RgbaImage::read_png(path)?;
    let (expected_pixels, _) = expected.bytes.as_chunks::<4>();
    let (actual_pixels, _) = actual.bytes.as_chunks::<4>();
    let pairs = expected_pixels.iter().zip(actual_pixels);
    let pixels = pairs
        .clone()
        .filter(|(a, b)| {
            a.iter()
                .zip(b.iter())
                .any(|(a, b)| a.abs_diff(*b) > tolerance.max_channel_delta)
        })
        .count();
    if expected.size == actual.size && pixels <= tolerance.max_differing_pixels {
        return Ok(());
    }
    let diagnostics = env::temp_dir()
        .join(format!("fret-test-{}", process::id()))
        .join(path.file_stem().unwrap_or_default());
    fs::create_dir_all(&diagnostics)?;
    expected.write_png(File::create(diagnostics.join("expected.png"))?)?;
    actual.write_png(File::create(diagnostics.join("actual.png"))?)?;
    if expected.size == actual.size {
        let bytes = pairs
            .flat_map(|(a, b)| {
                [
                    a[0].abs_diff(b[0]),
                    a[1].abs_diff(b[1]),
                    a[2].abs_diff(b[2]),
                    255,
                ]
            })
            .collect();
        RgbaImage {
            size: actual.size,
            bytes,
        }
        .write_png(File::create(diagnostics.join("diff.png"))?)?;
    }
    Err(GoldenError::Difference {
        fixture: path.into(),
        expected: expected.size,
        actual: actual.size,
        pixels,
        diagnostics,
    })
}
