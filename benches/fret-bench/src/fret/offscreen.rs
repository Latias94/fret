use std::{fs::File, io::BufWriter, path::Path, sync::mpsc, time::Duration};

use fret_render::{DrawList, UiSurface};
use fret_wgpu::{
    FrameRingUpload, FrameStats, PassTargetKey, StagingRing, UiPassState, UiRenderPass,
    WgpuUiRenderer,
};

use super::FrameOutput;
use crate::Gpu;

const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const DEPTH: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;

fn request_device() -> Result<(wgpu::Adapter, wgpu::Device, wgpu::Queue), String> {
    let instance = wgpu::Instance::default();
    let adapter = pollster::block_on(instance.request_adapter(&Default::default()))
        .map_err(|error| format!("wgpu adapter unavailable ({error})"))?;
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default()))
        .map_err(|error| format!("wgpu device unavailable ({error})"))?;
    Ok((adapter, device, queue))
}

fn target(device: &wgpu::Device, size: [u32; 2], format: wgpu::TextureFormat) -> wgpu::TextureView {
    device
        .create_texture(&wgpu::TextureDescriptor {
            label: Some("Fret benchmark attachment"),
            size: wgpu::Extent3d {
                width: size[0],
                height: size[1],
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | if format == FORMAT {
                    wgpu::TextureUsages::COPY_SRC
                } else {
                    wgpu::TextureUsages::empty()
                },
            view_formats: &[],
        })
        .create_view(&Default::default())
}

pub fn totals(stats: FrameStats) -> Gpu {
    Gpu {
        draw_calls: stats.draw_calls,
        instance_upload_bytes: stats.instance_upload_bytes,
        uploaded_bytes: stats.instance_upload_bytes + stats.atlas_upload_bytes,
    }
}

#[derive(Debug)]
pub struct Offscreen {
    adapter: wgpu::AdapterInfo,
    device: wgpu::Device,
    queue: wgpu::Queue,
    view: wgpu::TextureView,
    depth: Option<(wgpu::TextureView, wgpu::RenderPipeline)>,
    renderer: WgpuUiRenderer,
    state: UiPassState,
    ring: StagingRing,
    size: [u32; 2],
}

impl Offscreen {
    pub fn new(size: [u32; 2], caller_scene: bool) -> Result<Self, String> {
        let (adapter, device, queue) = request_device()?;
        let renderer = WgpuUiRenderer::new(&device, &adapter)
            .map_err(|error| format!("unsupported Fret renderer device ({error:?})"))?;
        let state = renderer.create_pass_state();
        let ring = StagingRing::with_chunk_size(&device, 2 * 1024 * 1024);
        let view = target(&device, size, FORMAT);
        let depth = caller_scene.then(|| (target(&device, size, DEPTH), scene_pipeline(&device)));
        Ok(Self {
            adapter: adapter.get_info(),
            device,
            queue,
            view,
            depth,
            renderer,
            state,
            ring,
            size,
        })
    }

    pub fn resize(&mut self, size: [u32; 2]) {
        if self.size == size {
            return;
        }
        self.view = target(&self.device, size, FORMAT);
        if let Some((depth, _)) = &mut self.depth {
            *depth = target(&self.device, size, DEPTH);
        }
        self.size = size;
    }

    pub fn render(&mut self, frame: &FrameOutput) -> Gpu {
        self.render_inner(Some(frame)).expect("rendered UI")
    }

    pub fn render_scene(&mut self) {
        assert!(self.depth.is_some());
        self.render_inner(None);
    }

    fn render_inner(&mut self, frame: Option<&FrameOutput>) -> Option<Gpu> {
        let gpu = frame.map(|frame| {
            let surface = UiSurface::Offscreen {
                width: self.size[0] as f32,
                height: self.size[1] as f32,
                scale_factor: 1.0,
            };
            let mut pass_target = PassTargetKey::new(FORMAT);
            if self.depth.is_some() {
                pass_target = pass_target.with_depth_format(DEPTH);
            }
            let mut upload_encoder = self.device.create_command_encoder(&Default::default());
            self.ring.begin_frame().expect("begin staging ring");
            let staged = self
                .renderer
                .prepare_with_ring(
                    &mut self.state,
                    &frame.list,
                    pass_target,
                    surface,
                    &frame.text,
                    FrameRingUpload {
                        encoder: &mut upload_encoder,
                        ring: &mut self.ring,
                    },
                )
                .expect("prepare offscreen UI");
            let stats = staged.stats();
            self.ring
                .finish(&mut upload_encoder)
                .expect("finish staging ring");
            let upload_submission = self.queue.submit([upload_encoder.finish()]);
            staged.submitted(&upload_submission);
            totals(stats)
        });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::BLACK),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: self.depth.as_ref().map(|(view, _)| {
                    wgpu::RenderPassDepthStencilAttachment {
                        view,
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Clear(1.0),
                            store: wgpu::StoreOp::Discard,
                        }),
                        stencil_ops: None,
                    }
                }),
                ..Default::default()
            });
            if let Some((_, pipeline)) = &self.depth {
                pass.set_pipeline(pipeline);
                pass.draw(0..3, 0..1);
            }
            if frame.is_some() {
                self.renderer
                    .render_screen(&self.state, &mut UiRenderPass::new(&mut pass, self.size))
                    .expect("record caller-owned pass");
            }
        }
        let submission = self.queue.submit([encoder.finish()]);
        self.device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: None,
            })
            .expect("complete offscreen submission");
        if frame.is_some() {
            self.ring.recall().expect("recall staging ring");
        }
        gpu
    }

    pub fn receipt(&self) -> serde_json::Value {
        serde_json::json!({
            "adapter": self.adapter.name,
            "backend": format!("{:?}", self.adapter.backend),
            "device_type": format!("{:?}", self.adapter.device_type),
            "adapter_driver": self.adapter.driver,
            "adapter_driver_info": self.adapter.driver_info,
            "attachment": "Rgba8Unorm, 1x, scale 1.0",
            "depth_attachment": self.depth.is_some().then_some("Depth32Float"),
        })
    }

    pub fn capture(&self, directory: &Path, case: &str) {
        let [width, height] = self.size;
        let row_bytes = width * 4;
        let alignment = wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let stride = row_bytes.div_ceil(alignment) * alignment;
        let readback = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Offscreen benchmark readback"),
            size: u64::from(stride) * u64::from(height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            self.view.texture().as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &readback,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: None,
                },
            },
            wgpu::Extent3d {
                width,
                height,
                depth_or_array_layers: 1,
            },
        );
        let submission = self.queue.submit([encoder.finish()]);
        let (send, receive) = mpsc::sync_channel(1);
        readback.map_async(wgpu::MapMode::Read, .., move |result| {
            send.send(result).unwrap()
        });
        let timeout = Duration::from_secs(10);
        self.device
            .poll(wgpu::PollType::Wait {
                submission_index: Some(submission),
                timeout: Some(timeout),
            })
            .unwrap();
        receive
            .recv_timeout(timeout)
            .unwrap()
            .expect("map offscreen pixels");
        let bytes = readback.get_mapped_range(..).unwrap();
        let mut pixels = Vec::with_capacity(row_bytes as usize * height as usize);
        for row in bytes.chunks_exact(stride as usize) {
            pixels.extend_from_slice(&row[..row_bytes as usize]);
        }
        write_capture(directory, case, self.size, &pixels, true);
    }
}

pub fn write_capture(
    directory: &Path,
    case: &str,
    [width, height]: [u32; 2],
    pixels: &[u8],
    linear: bool,
) {
    assert!(
        pixels
            .as_chunks::<4>()
            .0
            .iter()
            .any(|pixel| pixel[..3] != [0, 0, 0]),
        "rendered offscreen frame has no content"
    );
    let output = BufWriter::new(File::create(directory.join(format!("{case}.png"))).unwrap());
    let mut encoder = png::Encoder::new(output, width, height);
    encoder.set_color(png::ColorType::Rgba);
    encoder.set_depth(png::BitDepth::Eight);
    if linear {
        encoder.set_source_gamma(png::ScaledFloat::new(1.0));
    } else {
        encoder.set_source_srgb(png::SrgbRenderingIntent::Perceptual);
    }
    encoder
        .write_header()
        .unwrap()
        .write_image_data(pixels)
        .unwrap();
}

pub fn capture_if_requested(gpu: &Offscreen, case: &str) {
    if let Some(directory) = std::env::var_os("FRET_BENCH_CAPTURE_DIR") {
        gpu.capture(Path::new(&directory), case);
    }
}

fn scene_pipeline(device: &wgpu::Device) -> wgpu::RenderPipeline {
    let module = device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("Benchmark caller scene"),
        source: wgpu::ShaderSource::Wgsl(r#"
@vertex fn vertex(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    let points = array(vec4(-0.85, -0.65, 0.7, 1.0), vec4(0.9, -0.9, 0.8, 1.3), vec4(0.0, 0.95, 0.5, 0.95));
    return points[index];
}
@fragment fn fragment() -> @location(0) vec4<f32> {
    return vec4(0.05, 0.08, 0.12, 1.0);
}
"#.into()),
    });
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some("Benchmark caller scene"),
        layout: None,
        vertex: wgpu::VertexState {
            module: &module,
            entry_point: Some("vertex"),
            compilation_options: Default::default(),
            buffers: &[],
        },
        primitive: Default::default(),
        depth_stencil: PassTargetKey::new(FORMAT)
            .with_depth_format(DEPTH)
            .with_depth_write(true)
            .depth_stencil(),
        multisample: Default::default(),
        fragment: Some(wgpu::FragmentState {
            module: &module,
            entry_point: Some("fragment"),
            compilation_options: Default::default(),
            targets: &[Some(FORMAT.into())],
        }),
        multiview_mask: None,
        cache: None,
    })
}

pub fn check_glyphs(list: &DrawList) {
    assert!(
        !list.glyphs().is_empty(),
        "fixture did not extract any shaped text"
    );
}
