//! Offscreen `Rgba8UnormSrgb` rendering, golden fixtures, and pixel comparison.

use std::{
    borrow::Cow,
    env,
    ffi::OsStr,
    fs::{self, File},
    io::{BufRead, BufReader, BufWriter, Seek, Write},
    path::{Path, PathBuf},
    process,
    sync::{
        atomic::{AtomicU64, Ordering},
        mpsc,
    },
    time::Duration,
};

use fret_render::MaterialId;
use fret_wgpu::{
    FrameStats, MaterialDesc, PassTargetKey, WgpuUiRenderer, renderer::QUAD_SHADER_PRELUDE,
};
use thiserror::Error;

use crate::FretTester;

static ARTIFACT_SEQUENCE: AtomicU64 = AtomicU64::new(0);
const TARGET: PassTargetKey = PassTargetKey::new(wgpu::TextureFormat::Rgba8UnormSrgb);

/// The CC0 `sRGB-v4.icc` from <https://github.com/saucecontrol/Compact-ICC-Profiles>.
const SRGB_ICC_PROFILE: &[u8] = &[
    0x00, 0x00, 0x01, 0xe0, 0x6c, 0x63, 0x6d, 0x73, 0x04, 0x20, 0x00, 0x00, 0x6d, 0x6e, 0x74, 0x72,
    0x52, 0x47, 0x42, 0x20, 0x58, 0x59, 0x5a, 0x20, 0x07, 0xe2, 0x00, 0x03, 0x00, 0x14, 0x00, 0x09,
    0x00, 0x0e, 0x00, 0x1d, 0x61, 0x63, 0x73, 0x70, 0x4d, 0x53, 0x46, 0x54, 0x00, 0x00, 0x00, 0x00,
    0x73, 0x61, 0x77, 0x73, 0x63, 0x74, 0x72, 0x6c, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xf6, 0xd6, 0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0xd3, 0x2d,
    0x68, 0x61, 0x6e, 0x64, 0x79, 0xe9, 0xbf, 0x56, 0x5a, 0x3e, 0x01, 0xb6, 0x83, 0x23, 0x85, 0x55,
    0x46, 0xf7, 0x4f, 0xaa, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x00, 0x0a, 0x64, 0x65, 0x73, 0x63, 0x00, 0x00, 0x00, 0xfc, 0x00, 0x00, 0x00, 0x24,
    0x63, 0x70, 0x72, 0x74, 0x00, 0x00, 0x01, 0x20, 0x00, 0x00, 0x00, 0x22, 0x77, 0x74, 0x70, 0x74,
    0x00, 0x00, 0x01, 0x44, 0x00, 0x00, 0x00, 0x14, 0x63, 0x68, 0x61, 0x64, 0x00, 0x00, 0x01, 0x58,
    0x00, 0x00, 0x00, 0x2c, 0x72, 0x58, 0x59, 0x5a, 0x00, 0x00, 0x01, 0x84, 0x00, 0x00, 0x00, 0x14,
    0x67, 0x58, 0x59, 0x5a, 0x00, 0x00, 0x01, 0x98, 0x00, 0x00, 0x00, 0x14, 0x62, 0x58, 0x59, 0x5a,
    0x00, 0x00, 0x01, 0xac, 0x00, 0x00, 0x00, 0x14, 0x72, 0x54, 0x52, 0x43, 0x00, 0x00, 0x01, 0xc0,
    0x00, 0x00, 0x00, 0x20, 0x67, 0x54, 0x52, 0x43, 0x00, 0x00, 0x01, 0xc0, 0x00, 0x00, 0x00, 0x20,
    0x62, 0x54, 0x52, 0x43, 0x00, 0x00, 0x01, 0xc0, 0x00, 0x00, 0x00, 0x20, 0x6d, 0x6c, 0x75, 0x63,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x0c, 0x65, 0x6e, 0x55, 0x53,
    0x00, 0x00, 0x00, 0x08, 0x00, 0x00, 0x00, 0x1c, 0x00, 0x73, 0x00, 0x52, 0x00, 0x47, 0x00, 0x42,
    0x6d, 0x6c, 0x75, 0x63, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x01, 0x00, 0x00, 0x00, 0x0c,
    0x65, 0x6e, 0x55, 0x53, 0x00, 0x00, 0x00, 0x06, 0x00, 0x00, 0x00, 0x1c, 0x00, 0x43, 0x00, 0x43,
    0x00, 0x30, 0x00, 0x00, 0x58, 0x59, 0x5a, 0x20, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0xf6, 0xd6,
    0x00, 0x01, 0x00, 0x00, 0x00, 0x00, 0xd3, 0x2d, 0x73, 0x66, 0x33, 0x32, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x01, 0x0c, 0x3f, 0x00, 0x00, 0x05, 0xdd, 0xff, 0xff, 0xf3, 0x26, 0x00, 0x00, 0x07, 0x90,
    0x00, 0x00, 0xfd, 0x92, 0xff, 0xff, 0xfb, 0xa1, 0xff, 0xff, 0xfd, 0xa2, 0x00, 0x00, 0x03, 0xdc,
    0x00, 0x00, 0xc0, 0x71, 0x58, 0x59, 0x5a, 0x20, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x6f, 0xa0,
    0x00, 0x00, 0x38, 0xf2, 0x00, 0x00, 0x03, 0x8f, 0x58, 0x59, 0x5a, 0x20, 0x00, 0x00, 0x00, 0x00,
    0x00, 0x00, 0x62, 0x96, 0x00, 0x00, 0xb7, 0x89, 0x00, 0x00, 0x18, 0xda, 0x58, 0x59, 0x5a, 0x20,
    0x00, 0x00, 0x00, 0x00, 0x00, 0x00, 0x24, 0xa0, 0x00, 0x00, 0x0f, 0x85, 0x00, 0x00, 0xb6, 0xc4,
    0x70, 0x61, 0x72, 0x61, 0x00, 0x00, 0x00, 0x00, 0x00, 0x03, 0x00, 0x00, 0x00, 0x02, 0x66, 0x69,
    0x00, 0x00, 0xf2, 0xa7, 0x00, 0x00, 0x0d, 0x59, 0x00, 0x00, 0x13, 0xd0, 0x00, 0x00, 0x0a, 0x5b,
];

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
    #[error("invalid golden pixel overrides in {path:?}")]
    PixelOverrides {
        path: PathBuf,
        #[source]
        source: serde_json::Error,
    },
    #[error("pixel index {index} lies outside the {size:?} fixture for {path:?}")]
    PixelIndex {
        path: PathBuf,
        size: [u32; 2],
        index: usize,
    },
    #[error("invalid offscreen size {0:?}")]
    Size([u32; 2]),
    #[error("viewport {logical:?} at scale {scale} has no valid pixel extent")]
    ViewportSize { logical: [f32; 2], scale: f32 },
    #[error("offscreen size {actual:?} must match the viewport pixel extent {expected:?}")]
    SizeMismatch {
        expected: [u32; 2],
        actual: [u32; 2],
    },
    #[error("the retained frame is stale; pump the tester before capturing it")]
    StalePaint,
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

    /// Reads an RGBA8 PNG tagged with Fret's sRGB profile or an explicit sRGB chunk.
    pub fn read_png(path: &Path) -> Result<Self, GoldenError> {
        Self::decode_png(BufReader::new(File::open(path)?))
    }

    fn decode_png(source: impl BufRead + Seek) -> Result<Self, GoldenError> {
        let mut reader = png::Decoder::new(source).read_info()?;
        let info = reader.info();
        let is_srgb = match info.icc_profile.as_deref() {
            Some(profile) => profile == SRGB_ICC_PROFILE,
            None => info.srgb.is_some(),
        };
        if !is_srgb
            || (info.color_type, info.bit_depth) != (png::ColorType::Rgba, png::BitDepth::Eight)
        {
            return Err(GoldenError::Format);
        }
        let mut bytes = vec![0; reader.output_buffer_size().ok_or(GoldenError::Format)?];
        let info = reader.next_frame(&mut bytes)?;
        bytes.truncate(info.buffer_size());
        Ok(Self {
            size: [info.width, info.height],
            bytes,
        })
    }

    fn write_png(&self, output: impl Write) -> Result<(), GoldenError> {
        let [width, height] = self.size;
        let mut info = png::Info::with_size(width, height);
        info.color_type = png::ColorType::Rgba;
        info.bit_depth = png::BitDepth::Eight;
        info.icc_profile = Some(Cow::Borrowed(SRGB_ICC_PROFILE));
        let mut writer = png::Encoder::with_info(BufWriter::new(output), info)?.write_header()?;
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
        let renderer = WgpuUiRenderer::new(&device, &adapter)?;
        Ok(Self {
            device,
            queue,
            renderer,
        })
    }

    /// Registers a shader-clipped quad with premultiplied alpha for offscreen capture.
    /// The shader defines `vs_main` and `fs_main` using Fret's quad prelude.
    pub fn register_quad_material(&mut self, name: &str, shader: &str) -> MaterialId {
        let frame = self.renderer.material_layout();
        let layout = self
            .device
            .create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some(name),
                bind_group_layouts: &[Some(frame)],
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
                        format: TARGET.color_format(),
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
                extra_layouts: [None; 3],
            },
        )
    }

    /// Captures the tester's presented surface at `round(logical viewport × scale)`.
    pub fn capture(&mut self, tester: &FretTester, size: [u32; 2]) -> Result<Capture, GoldenError> {
        let [width, height] = size;
        let limits = self.device.limits();
        if size
            .into_iter()
            .any(|n| n == 0 || n > limits.max_texture_dimension_2d)
        {
            return Err(GoldenError::Size(size));
        }
        if tester.needs_paint() {
            return Err(GoldenError::StalePaint);
        }
        let logical = tester.viewport.size;
        let scale = tester.scale_factor();
        let pixels = logical.map(|extent| (f64::from(extent) * f64::from(scale)).round());
        if !pixels
            .into_iter()
            .all(|extent| (1.0..=f64::from(u32::MAX)).contains(&extent))
        {
            return Err(GoldenError::ViewportSize { logical, scale });
        }
        let expected = pixels.map(|extent| extent as u32);
        if size != expected {
            return Err(GoldenError::SizeMismatch {
                expected,
                actual: size,
            });
        }
        let row_bytes = width * 4;
        let alignment = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let stride = row_bytes.div_ceil(alignment) * alignment;
        let buffer_size = u64::from(stride) * u64::from(height);
        if buffer_size > limits.max_buffer_size {
            return Err(GoldenError::Size(size));
        }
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
            format: TARGET.color_format(),
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let view = target.create_view(&Default::default());
        let mut state = self.renderer.create_pass_state();
        state.set_glyph_display_transfer(fret_render::ColorTransfer::Srgb);
        let stats = self.renderer.prepare_with_resolver(
            &mut state,
            &self.queue,
            tester.draw_list(),
            TARGET,
            tester.surface(),
            &tester.text,
        )?;
        let mut encoder = self.device.create_command_encoder(&Default::default());
        self.renderer.prepare_layers(
            &mut state,
            &mut encoder,
            [width, height],
            fret_wgpu::BackdropSource::Clear(wgpu::Color::TRANSPARENT),
        )?;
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
            self.renderer.render_screen(
                &state,
                &mut fret_wgpu::UiRenderPass::new(&mut pass, [width, height]),
            )?;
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

/// Checks a PNG fixture with optional sibling `.pixels.json` overrides.
/// `FRET_UPDATE_GOLDENS=1` atomically replaces the overrides if present, or the PNG otherwise.
pub fn match_golden(
    path: &Path,
    actual: &RgbaImage,
    tolerance: GoldenTolerance,
) -> Result<(), GoldenError> {
    let update = env::var_os("FRET_UPDATE_GOLDENS").as_deref() == Some(OsStr::new("1"));
    let overrides_path = path.with_extension("pixels.json");
    let overrides = match fs::read(&overrides_path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return if update {
                replace_fixture(path, |output| actual.write_png(output))
            } else {
                compare_golden(path, &RgbaImage::read_png(path)?, actual, tolerance)
            };
        }
        Err(error) => return Err(error.into()),
    };
    let mut expected = RgbaImage::read_png(path)?;
    if update {
        return replace_fixture(&overrides_path, |output| {
            write_pixel_overrides(&overrides_path, &expected, actual, output)
        });
    }
    let changes: Vec<(usize, [u8; 4])> =
        serde_json::from_slice(&overrides).map_err(|source| GoldenError::PixelOverrides {
            path: overrides_path.clone(),
            source,
        })?;
    let (pixels, _) = expected.bytes.as_chunks_mut::<4>();
    for (index, rgba) in changes {
        let pixel = pixels
            .get_mut(index)
            .ok_or_else(|| GoldenError::PixelIndex {
                path: overrides_path.clone(),
                size: expected.size,
                index,
            })?;
        *pixel = rgba;
    }
    compare_golden(path, &expected, actual, tolerance)
}

fn write_pixel_overrides(
    path: &Path,
    baseline: &RgbaImage,
    actual: &RgbaImage,
    output: File,
) -> Result<(), GoldenError> {
    if baseline.size != actual.size {
        return Err(GoldenError::SizeMismatch {
            expected: baseline.size,
            actual: actual.size,
        });
    }
    let mut changes = actual
        .bytes
        .as_chunks::<4>()
        .0
        .iter()
        .zip(baseline.bytes.as_chunks::<4>().0)
        .enumerate()
        .filter(|(_, (actual, original))| actual != original)
        .map(|(index, (pixel, _))| (index, pixel))
        .peekable();
    let mut output = BufWriter::new(output);
    writeln!(output, "[")?;
    while let Some(change) = changes.next() {
        write!(output, "  ")?;
        serde_json::to_writer(&mut output, &change).map_err(|source| {
            GoldenError::PixelOverrides {
                path: path.to_path_buf(),
                source,
            }
        })?;
        let separator = if changes.peek().is_some() { "," } else { "" };
        writeln!(output, "{separator}")?;
    }
    writeln!(output, "]")?;
    output.flush()?;
    Ok(())
}

fn replace_fixture(
    path: &Path,
    write: impl FnOnce(File) -> Result<(), GoldenError>,
) -> Result<(), GoldenError> {
    if let Some(parent) = path
        .parent()
        .filter(|parent| !parent.as_os_str().is_empty())
    {
        fs::create_dir_all(parent)?;
    }
    let (draft, output) = loop {
        let draft = path.with_extension(format!("{}.tmp", artifact_id()));
        match File::create_new(&draft) {
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            result => break (draft, result?),
        }
    };
    let result = write(output).and_then(|()| Ok(fs::rename(&draft, path)?));
    if result.is_err() {
        let _ = fs::remove_file(draft);
    }
    result
}

fn compare_golden(
    path: &Path,
    expected: &RgbaImage,
    actual: &RgbaImage,
    tolerance: GoldenTolerance,
) -> Result<(), GoldenError> {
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
    use std::io::Cursor;

    use super::*;

    #[test]
    fn encodes_an_icc_profile_and_accepts_legacy_srgb_fixtures() {
        let image = RgbaImage {
            size: [1, 1],
            bytes: vec![10, 20, 30, 127],
        };
        let mut encoded = Vec::new();
        image.write_png(&mut encoded).unwrap();
        let reader = png::Decoder::new(Cursor::new(&encoded))
            .read_info()
            .unwrap();
        assert_eq!(reader.info().icc_profile.as_deref(), Some(SRGB_ICC_PROFILE));
        assert!(reader.info().srgb.is_none());
        assert_eq!(RgbaImage::decode_png(Cursor::new(&encoded)).unwrap(), image);

        let mut legacy = Vec::new();
        let mut encoder = png::Encoder::new(&mut legacy, 1, 1);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_source_srgb(png::SrgbRenderingIntent::RelativeColorimetric);
        let mut writer = encoder.write_header().unwrap();
        writer.write_image_data(&image.bytes).unwrap();
        writer.finish().unwrap();
        assert_eq!(RgbaImage::decode_png(Cursor::new(&legacy)).unwrap(), image);
    }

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
        let expected = RgbaImage::read_png(&fixture).unwrap();

        image.bytes[3] = 0;
        let GoldenError::Difference {
            pixels,
            diagnostics: alpha_dir,
            ..
        } = compare_golden(&fixture, &expected, &image, Default::default()).unwrap_err()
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
        } = compare_golden(&fixture, &expected, &image, Default::default()).unwrap_err()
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
