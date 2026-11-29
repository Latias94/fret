//! Offscreen `Rgba8UnormSrgb` rendering, PNG fixtures, and pixel comparison.

use std::{
    env,
    ffi::OsStr,
    fs::{self, File},
    io::{BufReader, BufWriter},
    path::{Path, PathBuf},
    process,
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::Duration,
};

use fret_render::{MaterialId, UiSurface};
use fret_wgpu::{
    FrameStats, MaterialDesc, PassTargetKey, WgpuUiRenderer, atlas::FontSource, ortho_projection,
    renderer::QUAD_SHADER_PRELUDE,
};
use thiserror::Error;

use crate::FretTester;

static ARTIFACT_SEQUENCE: AtomicU64 = AtomicU64::new(0);
const TARGET: PassTargetKey = PassTargetKey::new(wgpu::TextureFormat::Rgba8UnormSrgb, None, 1);

fn artifact_id() -> String {
    let sequence = ARTIFACT_SEQUENCE.fetch_add(1, Ordering::Relaxed);
    format!("{}-{sequence}", process::id())
}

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
        "fixture {fixture:?} differs from the capture ({expected:?} vs {actual:?}, {pixels} differing or missing pixels). See {diagnostics:?}"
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

    /// Registers a shader-clipped quad with premultiplied alpha for offscreen capture.
    /// The shader defines `vs_main` and `fs_main` using Fret's quad prelude.
    pub fn register_quad_material(&mut self, name: &str, shader: &str) -> MaterialId {
        let [globals, instances] = self.renderer.material_layouts();
        let layout = self
            .device
            .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(name),
                bind_group_layouts: &[Some(globals), Some(instances)],
                immediate_size: 0,
            });
        let module = self
            .device
            .create_shader_module(wgpu::ShaderModuleDescriptor {
                label: Some(name),
                source: wgpu::ShaderSource::Wgsl(format!("{QUAD_SHADER_PRELUDE}\n{shader}").into()),
            });
        let pipeline = self
            .device
            .create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(name),
                layout: Some(&layout),
                vertex: wgpu::VertexState {
                    module: &module,
                    entry_point: Some("vs_main"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(wgpu::FragmentState {
                    module: &module,
                    entry_point: Some("fs_main"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: TARGET.color_format,
                        blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                multiview_mask: None,
                cache: None,
            });
        self.renderer.register_material(
            name,
            MaterialDesc {
                target: TARGET,
                pipeline,
                shader_clipped: true,
                batchable: true,
                extra_layout: None,
            },
        )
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
            format: TARGET.color_format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = target.create_view(&Default::default());
        let mut state = self.renderer.create_pass_state();
        let stats = self.renderer.prepare_with_fonts(
            &mut state,
            &self.queue,
            tester.draw_list(),
            TARGET,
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
        let (draft, output) = loop {
            let draft = path.with_extension(format!("png.{}.tmp", artifact_id()));
            match File::create_new(&draft) {
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                result => break (draft, result?),
            }
        };
        let result = actual
            .write_png(output)
            .and_then(|()| Ok(fs::rename(&draft, path)?));
        if result.is_err() {
            let _ = fs::remove_file(draft);
        }
        return result;
    }
    compare_golden(path, actual, tolerance)
}

fn compare_golden(
    path: &Path,
    actual: &RgbaImage,
    tolerance: GoldenTolerance,
) -> Result<(), GoldenError> {
    let expected = RgbaImage::read_png(path)?;
    let overlap = [
        expected.size[0].min(actual.size[0]),
        expected.size[1].min(actual.size[1]),
    ];
    let area = |[width, height]: [u32; 2]| width as usize * height as usize;
    let mut pixels = area(expected.size) - area(overlap) + (area(actual.size) - area(overlap));
    let expected_rows = expected
        .bytes
        .as_chunks::<4>()
        .0
        .chunks_exact(expected.size[0] as usize);
    let actual_rows = actual
        .bytes
        .as_chunks::<4>()
        .0
        .chunks_exact(actual.size[0] as usize);
    let pairs = expected_rows
        .zip(actual_rows)
        .flat_map(|(a, b)| a.iter().zip(b));
    let deltas = pairs
        .map(|(a, b)| std::array::from_fn::<_, 4, _>(|channel| a[channel].abs_diff(b[channel])));
    pixels += deltas
        .clone()
        .filter(|delta| {
            delta
                .iter()
                .any(|&channel| channel > tolerance.max_channel_delta)
        })
        .count();
    if expected.size == actual.size && pixels <= tolerance.max_differing_pixels {
        return Ok(());
    }
    let diagnostics = loop {
        let dir = env::temp_dir().join(format!("fret-test-{}", artifact_id()));
        match fs::create_dir(&dir) {
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            result => {
                result?;
                break dir;
            }
        }
    };
    expected.write_png(File::create(diagnostics.join("expected.png"))?)?;
    actual.write_png(File::create(diagnostics.join("actual.png"))?)?;
    if expected.size == actual.size {
        let bytes = deltas
            .flat_map(|[r, g, b, a]| [r.max(a), g.max(a), b.max(a), 255])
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn diagnostics_include_alpha_and_count_missing_coordinates() {
        let dir = env::temp_dir().join(format!("fret-test-fixture-{}", artifact_id()));
        fs::create_dir(&dir).unwrap();
        let fixture = dir.join("shape.png");
        let mut image = RgbaImage {
            size: [2, 1],
            bytes: vec![10, 20, 30, 255, 50, 60, 70, 255],
        };
        image
            .write_png(File::create_new(&fixture).unwrap())
            .unwrap();

        image.bytes[3] = 0;
        let GoldenError::Difference {
            pixels,
            diagnostics: alpha_dir,
            ..
        } = compare_golden(&fixture, &image, Default::default()).unwrap_err()
        else {
            panic!("expected alpha difference")
        };
        assert_eq!(pixels, 1);
        let diff = RgbaImage::read_png(&alpha_dir.join("diff.png")).unwrap();
        assert_eq!(diff.pixel(0, 0), Some([255; 4]));
        assert_eq!(diff.pixel(1, 0), Some([0, 0, 0, 255]));

        image.bytes[3] = 255;
        image.size = [1, 2];
        let GoldenError::Difference {
            pixels,
            expected,
            actual,
            diagnostics: size_dir,
            ..
        } = compare_golden(&fixture, &image, Default::default()).unwrap_err()
        else {
            panic!("expected size difference")
        };
        assert_eq!((pixels, expected, actual), (2, [2, 1], [1, 2]));
        assert_ne!(alpha_dir, size_dir);
        for dir in [dir, alpha_dir, size_dir] {
            fs::remove_dir_all(dir).unwrap();
        }
    }
}
