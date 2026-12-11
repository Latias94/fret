use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

use fret_core::{
    InputEvent, InputResponse, KeyCode, KeyStroke, Modifiers, NodeId, PointerButton, PointerId,
    input::PointerPhase, text::TextLayoutCache,
};
use fret_data::frame::SurfaceFrameInput;
use fret_host::{
    HostWindowId, SurfaceId,
    session::{HostApp, HostCommand, HostedSurface},
};
use fret_render::{DrawCmd, Isolation, Rect, UiSurface};
use fret_wgpu::{FrameStats, PassTargetKey, UiPassState, WgpuUiRenderer};

use super::scene::{COLOR_FORMAT, texture};
use super::{CONSOLE, Editor, PREVIEW, Result, SCENE, SCENE_TEXTURES, SIZE, find, frame_input};

const TARGET: PassTargetKey = PassTargetKey::new(COLOR_FORMAT);
const TIMEOUT: Duration = Duration::from_secs(10);
const NARROW_SIZE: [u32; 2] = [880, 760];

struct HeadlessEditor {
    app: Box<Editor>,
    text: TextLayoutCache,
    now: Instant,
}

impl HeadlessEditor {
    fn new() -> Result<super::EditorBundle<Self>> {
        let mut text = super::editor_fonts(false);
        let (app, scene, console, preview) = Editor::new(&mut text)?;
        let now = Instant::now();
        Ok((Box::new(Self { app, text, now }), scene, console, preview))
    }

    fn frame(
        &mut self,
        id: SurfaceId,
        ui: &mut HostedSurface,
        size: [u32; 2],
        elapsed: Duration,
    ) -> Result<Vec<HostCommand>> {
        let mut input = frame_input(ui.root, size);
        input.delta_seconds = elapsed.as_secs_f32();
        match id {
            SCENE => self.app.prepare_scene(ui, input, &mut self.text)?,
            CONSOLE => self.app.prepare_console(ui)?,
            PREVIEW => self.app.prepare_preview(ui)?,
            _ => {}
        }
        let commands = if ui.store.has_pending_publication(&ui.tree) {
            let mut response = InputResponse::default();
            let commands = ui.settle_input_with_app(
                self.app.as_mut(),
                &mut Default::default(),
                (HostWindowId::PRIMARY, id),
                None,
                &mut response,
                &mut self.text,
            );
            if response.suppressed {
                return Err("Editor frame failed to publish pending effects".into());
            }
            commands
        } else {
            Vec::new()
        };
        self.now += elapsed;
        ui.step_with_app_at(id, input, self.now, &mut self.text, self.app.as_mut())?;
        Ok(commands)
    }

    fn dispatch(
        &mut self,
        id: SurfaceId,
        ui: &mut HostedSurface,
        event: InputEvent,
    ) -> Result<(InputResponse, Vec<HostCommand>)> {
        let size = ui
            .tree
            .bounds(ui.root)
            .map_or(SIZE, |r| [r.width as u32, r.height as u32]);
        let input = frame_input(ui.root, size);
        let (response, mut commands) = self.dispatch_input(id, ui, input, event)?;
        commands.extend(self.frame(id, ui, size, Duration::ZERO)?);
        Ok((response, commands))
    }

    fn dispatch_input(
        &mut self,
        id: SurfaceId,
        ui: &mut HostedSurface,
        input: SurfaceFrameInput,
        event: InputEvent,
    ) -> Result<(InputResponse, Vec<HostCommand>)> {
        ui.prepare_input_layout(id, &event, input, &mut self.text, self.app.as_mut())?;
        if self.app.intercept_input(id, ui, &event) {
            return Ok((
                InputResponse {
                    consumed: true,
                    ..Default::default()
                },
                Vec::new(),
            ));
        }
        let mut response = ui.controls.dispatch(
            &mut ui.tree,
            &mut ui.store,
            ui.root,
            event.clone(),
            Default::default(),
        );
        let commands = ui.settle_input_with_app(
            self.app.as_mut(),
            &mut Default::default(),
            (HostWindowId::PRIMARY, id),
            Some(&event),
            &mut response,
            &mut self.text,
        );
        Ok((response, commands))
    }

    fn interactive_snapshots(
        &mut self,
        scene: &mut HostedSurface,
        mut capture: impl FnMut(&mut Self, &mut HostedSurface, [u32; 2], &str) -> Result<()>,
    ) -> Result<()> {
        let settle = Duration::from_millis(200);
        let palette = super::palette::control(scene).ok_or("Missing palette control")?;
        let palette_trigger = palette
            .part(fret_base::PartId("trigger"))
            .ok_or("Missing palette trigger")?;
        let palette_panel = palette
            .part(fret_base::PartId("content"))
            .ok_or("Missing palette panel")?;
        for (trigger, layer, name) in [
            (
                find(scene, "tint-swatch")?,
                find(scene, "color-picker-panel")?,
                "editor-color-picker",
            ),
            (palette_trigger, palette_panel, "editor-command-palette"),
        ] {
            click(self, SCENE, scene, trigger)?;
            self.frame(SCENE, scene, SIZE, settle)?;
            if !scene.tree.layers().contains(layer) {
                return Err(format!("{name} did not open").into());
            }
            capture(self, scene, SIZE, name)?;
            key(self, SCENE, scene, KeyCode::Escape, Modifiers::default())?;
            self.frame(SCENE, scene, SIZE, settle)?;
            if scene.tree.layers().contains(layer) {
                return Err(format!("{name} did not close").into());
            }
        }
        self.frame(SCENE, scene, NARROW_SIZE, Duration::ZERO)?;
        capture(self, scene, NARROW_SIZE, "editor-inspector-narrow-280")?;
        self.frame(SCENE, scene, SIZE, Duration::ZERO)?;
        Ok(())
    }
}

fn center(ui: &HostedSurface, node: NodeId) -> [f32; 2] {
    let rect = ui
        .tree
        .visual_bounds(node)
        .unwrap_or_else(|| panic!("geometry for {:?}", ui.tree.key(node)));
    [rect.x + rect.width * 0.5, rect.y + rect.height * 0.5]
}

fn point(
    editor: &mut HeadlessEditor,
    id: SurfaceId,
    ui: &mut HostedSurface,
    phase: PointerPhase,
    p: [f32; 2],
) -> Result<Vec<HostCommand>> {
    Ok(editor.dispatch(id, ui, phase.at(PointerId::Mouse, p))?.1)
}

fn click(
    editor: &mut HeadlessEditor,
    id: SurfaceId,
    ui: &mut HostedSurface,
    node: NodeId,
) -> Result<Vec<HostCommand>> {
    let _ = ui.tree.scroll_into_view(ui.root, node);
    let size = ui
        .tree
        .bounds(ui.root)
        .map_or(SIZE, |r| [r.width as u32, r.height as u32]);
    editor.frame(id, ui, size, Duration::ZERO)?;
    let p = center(ui, node);
    point(
        editor,
        id,
        ui,
        PointerPhase::Down(PointerButton::Primary),
        p,
    )?;
    point(editor, id, ui, PointerPhase::Up(PointerButton::Primary), p)
}

fn key(
    editor: &mut HeadlessEditor,
    id: SurfaceId,
    ui: &mut HostedSurface,
    code: KeyCode,
    modifiers: Modifiers,
) -> Result<Vec<HostCommand>> {
    let stroke = KeyStroke {
        physical_key: None,
        key: code,
        modifiers,
    };
    let commands = editor
        .dispatch(
            id,
            ui,
            InputEvent::KeyDown {
                stroke: stroke.clone(),
                repeat: false,
            },
        )?
        .1;
    editor.dispatch(id, ui, InputEvent::KeyUp { stroke })?;
    Ok(commands)
}

fn keyed_click(
    editor: &mut HeadlessEditor,
    id: SurfaceId,
    ui: &mut HostedSurface,
    name: &str,
) -> Result<Vec<HostCommand>> {
    let node = find(ui, name)?;
    click(editor, id, ui, node)
}

struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    renderer: WgpuUiRenderer,
    pass: UiPassState,
    output: wgpu::Texture,
    view: wgpu::TextureView,
    reads_pixels: bool,
}

impl Gpu {
    fn new(adapter: &wgpu::Adapter) -> Result<Box<Self>> {
        let (device, queue) = pollster::block_on(adapter.request_device(&Default::default()))?;
        let renderer = WgpuUiRenderer::new(&device, adapter)?;
        let mut pass = renderer.create_pass_state();
        pass.set_glyph_display_transfer(fret_render::ColorTransfer::Srgb);
        let output = Self::output_texture(&device, SIZE);
        let view = output.create_view(&Default::default());
        Ok(Box::new(Self {
            device,
            queue,
            renderer,
            pass,
            output,
            view,
            reads_pixels: adapter.get_info().backend != wgpu::Backend::Noop,
        }))
    }

    fn output_texture(device: &wgpu::Device, size: [u32; 2]) -> wgpu::Texture {
        texture(
            device,
            "Editor smoke output",
            size,
            COLOR_FORMAT,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        )
    }

    fn step_editor(
        &mut self,
        editor: &mut HeadlessEditor,
        id: SurfaceId,
        ui: &mut HostedSurface,
        input: SurfaceFrameInput,
        encoder: &mut wgpu::CommandEncoder,
    ) -> Result<()> {
        let HeadlessEditor { app, text, now } = editor;
        match id {
            SCENE => {
                app.workspace.sync_preview_history(ui)?;
                app.prepare_scene(ui, input, text)?;
                super::trace_repaint(&ui.tree, ui.root, "prepare scene");
                app.workspace.draw_scene(
                    ui,
                    &self.device,
                    &self.queue,
                    &mut self.renderer,
                    encoder,
                );
                super::trace_repaint(&ui.tree, ui.root, "scene material");
            }
            CONSOLE => app.prepare_console(ui)?,
            PREVIEW => app.prepare_preview(ui)?,
            _ => {}
        }
        *now += Duration::from_secs_f32(input.delta_seconds);
        ui.step_with_app_at(id, input, *now, text, app.as_mut())?;
        Ok(())
    }

    fn frame(
        &mut self,
        editor: &mut HeadlessEditor,
        id: SurfaceId,
        ui: &mut HostedSurface,
        size: [u32; 2],
    ) -> Result<(FrameStats, wgpu::SubmissionIndex)> {
        if [self.output.width(), self.output.height()] != size {
            self.output = Self::output_texture(&self.device, size);
            self.view = self.output.create_view(&Default::default());
        }
        let mut encoder = self.device.create_command_encoder(&Default::default());
        let mut input = offscreen_input(ui.root, size);
        input.delta_seconds = 1.0 / 60.0;
        self.step_editor(editor, id, ui, input, &mut encoder)?;
        let renderer = &mut self.renderer;
        renderer.prepare_with_resolver(
            &mut self.pass,
            &self.queue,
            ui.draw_list(),
            TARGET,
            input.render_surface(),
            &editor.text,
        )?;
        renderer.prepare_layers(
            &mut self.pass,
            &mut encoder,
            size,
            fret_wgpu::BackdropSource::Clear(wgpu::Color::BLACK),
        )?;
        let stats = self.pass.last_stats();
        ui.frame_stats = stats;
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
                ..Default::default()
            });
            renderer.render_screen(
                &self.pass,
                &mut fret_wgpu::UiRenderPass::new(&mut pass, size),
            )?;
        }
        let submission = self.queue.submit([encoder.finish()]);
        Ok((stats, submission))
    }

    fn wait(&self, submission: wgpu::SubmissionIndex) -> Result<()> {
        self.device.poll(wgpu::PollType::Wait {
            submission_index: Some(submission),
            timeout: Some(TIMEOUT),
        })?;
        Ok(())
    }

    fn pixels(&self) -> Result<Vec<u8>> {
        let size = self.output.size();
        let stride = (size.width * 4).div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
            * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Editor smoke readback"),
            size: u64::from(stride) * u64::from(size.height),
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut encoder = self.device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            self.output.as_image_copy(),
            wgpu::TexelCopyBufferInfo {
                buffer: &buffer,
                layout: wgpu::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: None,
                },
            },
            size,
        );
        let submission = self.queue.submit([encoder.finish()]);
        let (tx, rx) = mpsc::channel();
        buffer.map_async(wgpu::MapMode::Read, .., move |result| {
            let _ = tx.send(result);
        });
        self.wait(submission)?;
        rx.recv_timeout(TIMEOUT)??;
        let mapping = buffer.get_mapped_range(..)?;
        let pixels = mapping
            .chunks_exact(stride as usize)
            .flat_map(|row| row[..size.width as usize * 4].iter().copied())
            .collect();
        Ok(pixels)
    }

    fn dump_frame(
        &mut self,
        editor: &mut HeadlessEditor,
        id: SurfaceId,
        ui: &mut HostedSurface,
        size: [u32; 2],
        path: &std::path::Path,
    ) -> Result<()> {
        let (_, submission) = self.frame(editor, id, ui, size)?;
        self.wait(submission)?;
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let rgba = self.pixels()?;
        let file = std::fs::File::create(path)?;
        let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), size[0], size[1]);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&rgba)?;
        Ok(())
    }
}

fn offscreen_input(root: NodeId, [width, height]: [u32; 2]) -> SurfaceFrameInput {
    frame_input(root, [width, height]).for_surface(UiSurface::Offscreen {
        width: width as f32,
        height: height as f32,
        scale_factor: 1.0,
    })
}

fn scene_bounds(ui: &HostedSurface) -> Result<Rect> {
    ui.draw_list()
        .commands()
        .iter()
        .find_map(|command| match command {
            DrawCmd::ExternalTexture {
                bounds, texture, ..
            } if *texture == super::scene::TEXTURE => Some(*bounds),
            _ => None,
        })
        .ok_or_else(|| "Editor draw list does not sample the 3D scene".into())
}

fn viewport_extent(editor: &HeadlessEditor, ui: &HostedSurface) -> Result<[f32; 2]> {
    let bounds = ui
        .tree
        .bounds(editor.app.workspace.viewport)
        .ok_or("Missing editor viewport layout")?;
    Ok([bounds.width, bounds.height])
}

fn scene_pixels(gpu: &Gpu, bounds: Rect) -> Result<Vec<[u8; 4]>> {
    let width = gpu.output.width();
    let height = gpu.output.height();
    let bounds = bounds
        .intersection(Rect::new(0.0, 0.0, width as f32, height as f32))
        .ok_or("Editor scene is outside the offscreen attachment")?;
    let left = bounds.x.ceil() as usize;
    let right = (bounds.x + bounds.width).floor() as usize;
    let top = bounds.y.ceil() as usize;
    let bottom = (bounds.y + bounds.height).floor() as usize;
    if left >= right || top >= bottom {
        return Err("Editor scene has no interior pixels".into());
    }
    let rgba = gpu.pixels()?;
    let stride = width as usize * 4;
    let pixels: Vec<_> = rgba
        .chunks_exact(stride)
        .skip(top)
        .take(bottom - top)
        .flat_map(|row| row[left * 4..right * 4].as_chunks::<4>().0.iter().copied())
        .collect();
    let first = pixels.first().ok_or("Editor scene readback is empty")?;
    if pixels.iter().all(|pixel| pixel[..3] == first[..3]) {
        return Err("Editor scene readback is a flat color".into());
    }
    Ok(pixels)
}

fn check_scene_update(
    editor: &mut HeadlessEditor,
    ui: &mut HostedSurface,
    gpu: &mut Gpu,
    size: [u32; 2],
    phase: &str,
    replace_view: bool,
) -> Result<FrameStats> {
    if std::env::var_os("FRET_AUDIT_TRACE").is_some() {
        use std::sync::atomic::{AtomicUsize, Ordering};
        struct InvalidationTrace(AtomicUsize);
        impl fret_core::observe::UiObserver for InvalidationTrace {
            fn on_frame(&self, _: fret_core::observe::CoreFrameStats) {}
            fn on_invalidation(
                &self,
                node: NodeId,
                flags: fret_core::DirtyFlags,
                cause: fret_core::observe::InvalidationCause,
            ) {
                if format!("{node:?}").starts_with("NodeId(76v1)")
                    && self.0.fetch_add(1, Ordering::Relaxed) < 2
                {
                    eprintln!("{node:?} {flags:?} {cause:?}\n{}", std::backtrace::Backtrace::force_capture());
                }
            }
        }
        for node in ui.tree.node_ids().filter(|node| {
            matches!(format!("{node:?}").as_str(), "NodeId(76v1)" | "NodeId(129v1)")
        }) {
            eprintln!("{node:?} {:?} {:?}", ui.tree.kind(node), ui.tree.style(node));
        }
        ui.tree.set_observer(Some(std::sync::Arc::new(InvalidationTrace(AtomicUsize::new(0)))));
    }
    let mut warm = false;
    for _ in 0..16 {
        let before = ui.draw_list().cache_key();
        let (stats, submission) = gpu.frame(editor, SCENE, ui, size)?;
        gpu.wait(submission)?;
        if std::env::var_os("FRET_AUDIT_TRACE").is_some() {
            eprintln!(
                "{phase}: {:?} -> {:?}, motion={}, uploads={} / {}",
                before,
                ui.draw_list().cache_key(),
                ui.tree.has_active_animations(),
                stats.instance_upload_bytes,
                stats.atlas_upload_bytes,
            );
        }
        if ui.draw_list().cache_key() == before
            && stats.external_textures == SCENE_TEXTURES
            && stats.glyph_instances != 0
            && stats.instance_upload_bytes == 0
            && stats.atlas_upload_bytes == 0
            && stats.deferred_glyph_rasters == 0
        {
            warm = true;
            break;
        }
    }
    if !warm {
        return Err(format!(
            "{phase} did not settle with a retained draw list: {:?}",
            ui.frame_stats
        )
        .into());
    }

    let key = ui.draw_list().cache_key();
    let bounds = scene_bounds(ui)?;
    let before = gpu
        .reads_pixels
        .then(|| scene_pixels(gpu, bounds))
        .transpose()?;
    let workspace = &mut editor.app.workspace;
    let _old_scene = if replace_view {
        workspace.gpu.take()
    } else {
        None
    };
    workspace.camera.orbit(58.0, 21.0);
    workspace.scene_dirty = true;
    let (stats, submission) = gpu.frame(editor, SCENE, ui, size)?;
    if ui.draw_list().cache_key() != key {
        return Err(format!("{phase} re-extracted the editor UI").into());
    }
    if stats.instance_upload_bytes != 0
        || stats.atlas_upload_bytes != 0
        || stats.external_textures != SCENE_TEXTURES
    {
        return Err(format!("{phase} did not reuse the prepared editor UI: {stats:?}").into());
    }
    gpu.wait(submission)?;
    let pixel_result = if let Some(before) = before {
        let changed = before
            .iter()
            .zip(scene_pixels(gpu, bounds)?)
            .filter(|(old, new)| {
                old[..3]
                    .iter()
                    .zip(&new[..3])
                    .any(|(old, new)| old.abs_diff(*new) >= 8)
            })
            .count();
        if changed < 64 {
            return Err(format!("{phase} changed only {changed} scene pixels").into());
        }
        format!("{changed} changed scene pixels")
    } else {
        "NOOP command validation".into()
    };
    println!(
        "editor {phase}: {pixel_result}, ui_extractions=0, instance_upload_bytes={}, atlas_upload_bytes={}, layer_pass_count={}, filter_pass_count={}, backdrop_copy_bytes={}, peak_offscreen_attachment_bytes={}",
        stats.instance_upload_bytes,
        stats.atlas_upload_bytes,
        stats.layer_pass_count,
        stats.filter_pass_count,
        stats.backdrop_copy_bytes,
        stats.peak_offscreen_attachment_bytes,
    );
    Ok(stats)
}

fn check_scene_redraws(
    editor: &mut HeadlessEditor,
    ui: &mut HostedSurface,
    gpu: &mut Gpu,
) -> Result<()> {
    check_scene_update(editor, ui, gpu, SIZE, "scene orbit", false)?;
    let before = viewport_extent(editor, ui)?;
    check_scene_update(editor, ui, gpu, NARROW_SIZE, "resized scene orbit", false)?;
    if viewport_extent(editor, ui)? == before {
        return Err("Resizing the editor did not resize the 3D viewport".into());
    }

    let viewport = editor.app.workspace.viewport;
    let isolate = gpu.renderer.isolated_layer_target().is_some();
    if isolate {
        ui.tree
            .node_mut(viewport)?
            .edit_style(|style| style.isolation = Isolation::Isolate)?;
    }
    let stats = check_scene_update(editor, ui, gpu, NARROW_SIZE, "scene view replacement", true)?;
    if isolate && (stats.layer_pass_count == 0 || stats.peak_offscreen_attachment_bytes == 0) {
        return Err("The isolated editor viewport did not record its layer prepass".into());
    }
    Ok(())
}

fn benchmark(
    editor: &mut HeadlessEditor,
    ui: &mut HostedSurface,
    gpu: &mut Gpu,
    id: SurfaceId,
    enforce: bool,
) -> Result<()> {
    const WARMUP: usize = 16;
    const SAMPLES: usize = 120;
    let panel = if id == SCENE {
        editor.app.workspace.hierarchy.panel
    } else {
        editor.app.console.rows.panel
    };
    if id == SCENE {
        let midpoint = ui.tree.scroll_limit(panel).map(|limit| limit * 0.5);
        let _ = ui.tree.set_scroll_offset(panel, midpoint);
    }
    let mut submit = Vec::with_capacity(SAMPLES);
    let mut wait = Vec::with_capacity(SAMPLES);
    let mut draws = 0;
    let mut nodes = 0;
    for frame in 0..WARMUP + SAMPLES {
        let start = Instant::now();
        if id == SCENE {
            editor.app.workspace.camera.orbit(1.25, 0.25);
            editor.app.workspace.scene_dirty = true;
        }
        let bounds = ui
            .tree
            .bounds(panel)
            .ok_or("Missing benchmark scroll viewport")?;
        let point = [
            bounds.x + bounds.width * 0.5,
            bounds.y + bounds.height * 0.5,
        ];
        let direction = if frame % 32 < 16 { -1.0 } else { 1.0 };
        let before = ui.tree.scroll_offset(panel);
        let (response, _) = editor.dispatch(
            id,
            ui,
            PointerPhase::Wheel([0.0, direction * 26.0], Default::default())
                .at(PointerId::Mouse, point),
        )?;
        if !response.consumed || (id == SCENE && before == ui.tree.scroll_offset(panel)) {
            return Err(format!("Wheel did not scroll on benchmark frame {}", frame + 1).into());
        }
        let (stats, submission) = gpu.frame(editor, id, ui, SIZE)?;
        if id == SCENE && stats.external_textures != SCENE_TEXTURES {
            return Err("Scene texture is missing from the render pass".into());
        }
        let encoded = start.elapsed();
        gpu.wait(submission)?;
        if frame >= WARMUP {
            submit.push(encoded);
            wait.push(start.elapsed());
            draws = draws.max(stats.draw_calls);
            nodes = nodes.max(ui.tree.len());
        }
    }
    submit.sort_unstable();
    wait.sort_unstable();
    let p95 = SAMPLES * 95 / 100 - 1;
    let ms = |duration: Duration| duration.as_secs_f64() * 1000.0;
    println!(
        "surface {}: CPU submit p95 {:.3} ms, submit + GPU wait p95 {:.3} ms, max {draws} draws and {nodes} resident nodes",
        id.0,
        ms(submit[p95]),
        ms(wait[p95])
    );
    if enforce && id == SCENE && wait[p95] > Duration::from_micros(8_330) {
        return Err(format!("Scene exceeded 8.33 ms p95 ({:.3} ms)", ms(wait[p95])).into());
    }
    Ok(())
}

pub(super) fn capture_reel(dir: &std::path::Path) -> Result<()> {
    use std::fmt::Write as _;

    std::fs::create_dir_all(dir)?;
    let (mut editor, mut scene, _logs, _preview) = HeadlessEditor::new()?;
    let instance = wgpu::Instance::default();
    let adapter = pollster::block_on(instance.request_adapter(&Default::default()))?;
    let mut gpu = Gpu::new(&adapter)?;

    let mut delays = String::new();
    let mut index = 0usize;
    let mut snap = |editor: &mut HeadlessEditor,
                    scene: &mut HostedSurface,
                    gpu: &mut Gpu,
                    delay_ms: u32|
     -> Result<()> {
        let name = format!("f{index:03}.png");
        gpu.dump_frame(editor, SCENE, scene, SIZE, &dir.join(&name))?;
        let _ = writeln!(delays, "{name} {delay_ms}");
        index += 1;
        Ok(())
    };

    let panel = editor.app.workspace.hierarchy.panel;
    let wheel_at = |scene: &HostedSurface| -> Result<[f32; 2]> {
        let bounds = scene.tree.bounds(panel).ok_or("Missing hierarchy panel")?;
        Ok([
            bounds.x + bounds.width * 0.5,
            bounds.y + bounds.height * 0.5,
        ])
    };

    // Warm up layout & initial scene frame
    editor.frame(SCENE, &mut scene, SIZE, Duration::from_millis(16))?;

    // 1. Live 3D viewport orbit + outliner scrolling
    for step in 0..14 {
        editor.app.workspace.camera.orbit(3.2, 0.35);
        editor.app.workspace.scene_dirty = true;
        if step >= 3 {
            let pt = wheel_at(&scene)?;
            let _ = editor.dispatch(
                SCENE,
                &mut scene,
                PointerPhase::Wheel([0.0, -42.0], Default::default()).at(PointerId::Mouse, pt),
            )?;
        }
        editor.frame(SCENE, &mut scene, SIZE, Duration::from_millis(40))?;
        snap(&mut editor, &mut scene, &mut gpu, 70)?;
    }

    // 2. Open OKHSL Color Picker popover while 3D viewport stays live
    keyed_click(&mut editor, SCENE, &mut scene, "tint-swatch")?;
    for step in 0..10 {
        editor.app.workspace.camera.orbit(2.4, -0.25);
        editor.app.workspace.scene_dirty = true;
        editor.frame(SCENE, &mut scene, SIZE, Duration::from_millis(45))?;
        snap(
            &mut editor,
            &mut scene,
            &mut gpu,
            if step == 9 { 180 } else { 85 },
        )?;
    }
    key(
        &mut editor,
        SCENE,
        &mut scene,
        KeyCode::Escape,
        Modifiers::default(),
    )?;
    editor.frame(SCENE, &mut scene, SIZE, Duration::from_millis(120))?;

    // 3. Open Command Palette + filter query matching live commands
    keyed_click(&mut editor, SCENE, &mut scene, "palette-open")?;
    for step in 0..10 {
        if step == 3 {
            let _ = editor.dispatch(SCENE, &mut scene, InputEvent::TextCommit("cam".into()))?;
        }
        editor.app.workspace.camera.orbit(1.8, 0.15);
        editor.app.workspace.scene_dirty = true;
        editor.frame(SCENE, &mut scene, SIZE, Duration::from_millis(50))?;
        snap(
            &mut editor,
            &mut scene,
            &mut gpu,
            if step == 9 { 200 } else { 90 },
        )?;
    }
    key(
        &mut editor,
        SCENE,
        &mut scene,
        KeyCode::Escape,
        Modifiers::default(),
    )?;
    editor.frame(SCENE, &mut scene, SIZE, Duration::from_millis(120))?;

    // 4. Smooth return orbit & scroll back up
    for _ in 0..10 {
        editor.app.workspace.camera.orbit(3.0, -0.2);
        editor.app.workspace.scene_dirty = true;
        let pt = wheel_at(&scene)?;
        let _ = editor.dispatch(
            SCENE,
            &mut scene,
            PointerPhase::Wheel([0.0, 48.0], Default::default()).at(PointerId::Mouse, pt),
        )?;
        editor.frame(SCENE, &mut scene, SIZE, Duration::from_millis(40))?;
        snap(&mut editor, &mut scene, &mut gpu, 75)?;
    }

    std::fs::write(dir.join("delays.txt"), delays)?;
    println!("Captured {index} editor reel frames to {}", dir.display());
    Ok(())
}

pub(super) fn run(enforce_budget: bool, dump_dir: Option<std::path::PathBuf>) -> Result<()> {
    let (mut editor, mut scene, mut logs, mut preview) = HeadlessEditor::new()?;
    let instance = wgpu::Instance::default();
    let adapter = pollster::block_on(instance.request_adapter(&Default::default()))?;
    let info = adapter.get_info();
    println!(
        "editor offscreen: {} ({:?}, {:?})",
        info.name, info.backend, info.device_type
    );
    let mut gpu = Gpu::new(&adapter)?;
    if let Some(dir) = dump_dir {
        for (id, ui, name) in [
            (SCENE, &mut scene, "editor-scene"),
            (CONSOLE, &mut logs, "editor-console"),
            (PREVIEW, &mut preview, "editor-preview"),
        ] {
            gpu.dump_frame(&mut editor, id, ui, SIZE, &dir.join(format!("{name}.png")))?;
        }
        editor.interactive_snapshots(&mut scene, |editor, scene, size, name| {
            gpu.dump_frame(editor, SCENE, scene, size, &dir.join(format!("{name}.png")))
        })?;
    }
    let enforce = enforce_budget || !cfg!(debug_assertions);
    benchmark(&mut editor, &mut scene, &mut gpu, SCENE, enforce)?;
    benchmark(&mut editor, &mut logs, &mut gpu, CONSOLE, false)?;
    check_scene_redraws(&mut editor, &mut scene, &mut gpu)?;
    println!(
        "{}",
        if enforce {
            "EDITOR_HEADLESS_OK"
        } else {
            "EDITOR_HEADLESS_SMOKE_OK"
        }
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::super::{
        PRIMARY, Smoke, SmokeMode, SmokeRun, config, docking, model, studio::STAGE,
    };
    use super::*;
    use dockspace::{
        CloseDecision as DockCloseDecision, CloseOutcome, CloseScope, Dockspace, DragModifiers,
        DragSource, DropZone, ExternalKey, LayoutDirection, LogicalPoint, LogicalRect, TabKey,
    };
    use fret_base::RowKey;
    use fret_core::{NavDirection, PseudoState, layout::Direction};
    use fret_data::{
        UiReflect,
        i18n::{L10nRequest, Localizer, PseudoLocalizer},
    };
    use fret_dockspace::{
        DockChromeState, DockInputController, PointerClearance, SolvedSurface, StaticMetrics,
        TabLabelMeasurer, TabTextNodes,
    };
    use fret_host::{CloseDecision, CloseReason, session::HostSession};
    use fret_inspector::TargetId;

    use super::super::with_workbench_stack;

    #[test]
    fn editor_scene_redraws_reuse_prepared_ui() -> Result<()> {
        with_workbench_stack(|| {
            let backends = wgpu::Instance::enabled_backend_features();
            let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
                backends: backends - wgpu::Backends::NOOP,
                ..wgpu::InstanceDescriptor::new_without_display_handle()
            });
            let adapter = match pollster::block_on(instance.request_adapter(&Default::default())) {
                Ok(adapter) => Some(adapter),
                Err(_) if backends.contains(wgpu::Backends::NOOP) => {
                    let mut descriptor = wgpu::InstanceDescriptor::new_without_display_handle();
                    descriptor.backends = wgpu::Backends::NOOP;
                    descriptor.backend_options.noop = wgpu::NoopBackendOptions::enabled();
                    let noop = wgpu::Instance::new(descriptor);
                    Some(pollster::block_on(
                        noop.request_adapter(&Default::default()),
                    )?)
                }
                Err(error) => {
                    eprintln!("Editor redraw gate is exercising retained UI only: {error}");
                    None
                }
            };
            let (mut editor, mut ui, _, _) = HeadlessEditor::new()?;
            if let Some(adapter) = adapter {
                let mut gpu = Gpu::new(&adapter)?;
                return check_scene_redraws(&mut editor, &mut ui, &mut gpu);
            }
            let mut extent = None;
            for size in [SIZE, NARROW_SIZE] {
                for _ in 0..4 {
                    editor.frame(SCENE, &mut ui, size, Duration::ZERO)?;
                }
                scene_bounds(&ui)?;
                let resized = Some(viewport_extent(&editor, &ui)?);
                assert_ne!(extent, resized);
                extent = resized;
                let key = ui.draw_list().cache_key();
                editor.app.workspace.camera.orbit(58.0, 21.0);
                editor.app.workspace.scene_dirty = true;
                editor.frame(SCENE, &mut ui, size, Duration::ZERO)?;
                assert_eq!(ui.draw_list().cache_key(), key);
            }
            Ok(())
        })
    }

    fn primary() -> Modifiers {
        Modifiers {
            meta: cfg!(target_os = "macos"),
            ctrl: !cfg!(target_os = "macos"),
            ..Default::default()
        }
    }

    fn enter(
        editor: &mut HeadlessEditor,
        id: SurfaceId,
        ui: &mut HostedSurface,
        value: &str,
    ) -> Result<Vec<HostCommand>> {
        key(editor, id, ui, KeyCode::Character("a".into()), primary())?;
        editor.dispatch(id, ui, InputEvent::TextCommit(value.into()))?;
        key(editor, id, ui, KeyCode::Enter, Default::default())
    }

    fn labelled(ui: &HostedSurface, name: &str) -> Result<NodeId> {
        let mut nodes = vec![ui.root];
        while let Some(node) = nodes.pop() {
            if ui.tree.eligibility(node).is_painted()
                && ui.tree.semantic_node(node).and_then(|n| n.label).as_deref() == Some(name)
            {
                return Ok(node);
            }
            nodes.extend(ui.tree.children(node).iter().rev().copied());
        }
        Err(format!("Missing accessible control {name}").into())
    }

    fn field(ui: &HostedSurface, name: &str, part: &str) -> Result<NodeId> {
        let tree = &ui.tree;
        let row = tree
            .node_ids()
            .find_map(|node| {
                (tree.text_content(node)?.as_str() == name).then_some(())?;
                std::iter::successors(tree.parent(node), |&parent| tree.parent(parent))
                    .find(|&parent| tree.key(parent) == Some("property"))
            })
            .ok_or_else(|| format!("Missing field {name}"))?;
        tree.find_by_key(row, part)
            .ok_or_else(|| format!("Missing {part} in {name}").into())
    }

    #[test]
    fn editor_menu_selection_undoes_redoes_and_sets_a_save_point() -> Result<()> {
        with_workbench_stack(|| {
            let (mut editor, mut scene, _, _) = HeadlessEditor::new()?;
            let checkbox = field(&scene, "Visible", "boolean-field")?;
            let visible = *scene
                .tree
                .children(checkbox)
                .first()
                .ok_or("Visible checkbox trigger")?;
            let initially_visible = editor.app.workspace.document.targets.objects[0].visible;
            click(&mut editor, SCENE, &mut scene, visible)?;
            assert!(editor.app.workspace.document.history.is_dirty());
            assert_eq!(editor.app.pane_title(SCENE), Some("Scene *"));
            assert_eq!(editor.app.pane_title(PREVIEW), Some("Preview *"));
            assert_eq!(
                editor.app.close_decision(&[PREVIEW], CloseReason::Window),
                CloseDecision::Cancel
            );
            assert_eq!(
                editor.app.close_decision(&[CONSOLE], CloseReason::Window),
                CloseDecision::Allow
            );
            assert_eq!(
                editor
                    .app
                    .close_decision(&[SCENE, CONSOLE, PREVIEW], CloseReason::SessionExit),
                CloseDecision::Cancel
            );

            for (menu, item, expected_visibility) in [
                ("Edit", "Undo", initially_visible),
                ("Edit", "Redo", !initially_visible),
                ("File", "Set save point", !initially_visible),
            ] {
                let header = labelled(&scene, menu)?;
                click(&mut editor, SCENE, &mut scene, header)?;
                editor.frame(SCENE, &mut scene, SIZE, Duration::from_millis(150))?;
                let entry = labelled(&scene, item)?;
                let layer = scene
                    .tree
                    .surface_layers(scene.root)
                    .find(|layer| layer.kind == fret_core::behaviors::LayerKind::Menu)
                    .ok_or("missing open menu")?;
                assert!(
                    std::iter::successors(Some(entry), |&node| scene.tree.parent(node))
                        .any(|node| node == layer.root)
                );
                click(&mut editor, SCENE, &mut scene, entry)?;
                assert_eq!(
                    editor.app.workspace.document.targets.objects[0].visible, expected_visibility,
                    "{item}"
                );
                assert!(
                    scene.tree.layer_surface(layer.root).is_none()
                        || scene
                            .tree
                            .pseudo_state(layer.root)
                            .contains(PseudoState::EXITING),
                    "{item}"
                );
                editor.frame(SCENE, &mut scene, SIZE, Duration::from_millis(150))?;
                assert!(scene.tree.layer_surface(layer.root).is_none());
            }
            assert!(!editor.app.workspace.document.history.is_dirty());
            assert_eq!(editor.app.pane_title(SCENE), Some("Scene"));
            assert_eq!(
                editor
                    .app
                    .close_decision(&[SCENE], CloseReason::SessionExit),
                CloseDecision::Allow
            );
            assert_eq!(
                editor.app.close_decision(&[SCENE], CloseReason::Window),
                CloseDecision::Cancel
            );
            assert_eq!(
                editor.app.close_decision(&[PREVIEW], CloseReason::Window),
                CloseDecision::Allow
            );
            assert_eq!(editor.app.workspace.document.history.undo_len(), 1);
            Ok(())
        })
    }

    #[test]
    fn outliner_eye_and_inspector_visibility_share_undo_history() -> Result<()> {
        with_workbench_stack(|| {
            let (mut editor, mut scene, _, _) = HeadlessEditor::new()?;
            let state = |editor: &HeadlessEditor| {
                let document = &editor.app.workspace.document;
                (
                    document.targets.objects[0].visible,
                    document.history.cursor(),
                )
            };
            let checkbox = field(&scene, "Visible", "boolean-field")?;
            let visible = scene
                .tree
                .children(checkbox)
                .first()
                .copied()
                .ok_or("Visible checkbox trigger")?;
            click(&mut editor, SCENE, &mut scene, visible)?;
            assert_eq!(state(&editor), (false, 1));

            let row = editor
                .app
                .workspace
                .hierarchy
                .row(0)
                .ok_or("Outliner row")?;
            let eye = scene
                .tree
                .find_by_key(row, "outline-eye")
                .ok_or("Eye button")?;
            click(&mut editor, SCENE, &mut scene, eye)?;
            assert!(state(&editor).0);

            for expected in [(false, 1), (true, 0)] {
                key(
                    &mut editor,
                    SCENE,
                    &mut scene,
                    KeyCode::Character("z".into()),
                    primary(),
                )?;
                assert_eq!(state(&editor), expected);
            }
            Ok(())
        })
    }

    #[test]
    fn outliner_layer_button_targets_the_filtered_row_key() -> Result<()> {
        with_workbench_stack(|| {
            let (mut editor, mut scene, _, _) = HeadlessEditor::new()?;
            keyed_click(&mut editor, SCENE, &mut scene, "outline-search")?;
            enter(&mut editor, SCENE, &mut scene, "Sector 0002")?;
            let workspace = &editor.app.workspace;
            let view = workspace.hierarchy.view();
            let row_key = RowKey::Uint(10);
            assert!(view.visible_typed_keys().eq([&row_key]));
            let mount = view
                .row_mount(&row_key.focus_key())
                .ok_or("Filtered Outliner row")?;
            let layer = scene
                .tree
                .find_by_key(mount.root(), "outline-layer")
                .ok_or("Missing Outliner layer button")?;
            assert_eq!(mount.tag(layer), Some("button"));
            assert_eq!(
                scene.tree.semantic_node(layer).and_then(|node| node.label),
                Some("Change layer".into())
            );
            assert!(
                !scene
                    .tree
                    .pseudo_state(layer)
                    .contains(PseudoState::CHECKED)
            );
            let selected = workspace.selected.clone();

            click(&mut editor, SCENE, &mut scene, layer)?;

            assert!(
                scene
                    .tree
                    .pseudo_state(layer)
                    .contains(PseudoState::CHECKED)
            );
            assert_eq!(editor.app.workspace.selected, selected);
            assert_eq!(
                super::super::get_str(&scene.store, "editor.status"),
                Some("Object moved to layer 2")
            );
            Ok(())
        })
    }

    #[test]
    fn asset_click_updates_grid_and_active_asset() -> Result<()> {
        with_workbench_stack(|| {
            use fret_core::semantics::SemanticsFlags;

            let (mut editor, mut scene, _, _) = HeadlessEditor::new()?;
            let stage = labelled(&scene, "Stage")?;
            let row_key = fret_grid::RowKey::Uint(STAGE.0);
            click(&mut editor, SCENE, &mut scene, stage)?;
            let selected = |editor: &HeadlessEditor| {
                editor
                    .app
                    .workspace
                    .assets
                    .grid
                    .selected()
                    .contains(&row_key)
            };
            assert!(selected(&editor));
            assert_eq!(
                scene
                    .store
                    .find_path("editor.active_asset")
                    .and_then(|path| scene.store.get(path)),
                Some(&fret_core::UiValue::U64(STAGE.0))
            );
            assert!(
                scene
                    .tree
                    .semantic_node(stage)
                    .unwrap()
                    .flags
                    .contains(SemanticsFlags::SELECTED)
            );

            scene.tree.set_input_modifiers(primary());
            click(&mut editor, SCENE, &mut scene, stage)?;
            assert!(!selected(&editor));
            assert!(
                !scene
                    .tree
                    .semantic_node(stage)
                    .unwrap()
                    .flags
                    .contains(SemanticsFlags::SELECTED)
            );
            Ok(())
        })
    }

    #[test]
    fn ordinary_asset_click_replaces_the_previous_selection() -> Result<()> {
        with_workbench_stack(|| {
            let (mut editor, mut scene, _, _) = HeadlessEditor::new()?;
            for (label, id) in [("Stage", STAGE), ("Optics", super::super::studio::OPTICS)] {
                let tile = labelled(&scene, label)?;
                click(&mut editor, SCENE, &mut scene, tile)?;
                assert_eq!(
                    editor.app.workspace.assets.selection_value(),
                    fret_core::UiValue::List([id.0.into()].into()),
                );
                assert_eq!(
                    scene
                        .store
                        .find_path("editor.active_asset")
                        .and_then(|path| scene.store.get(path)),
                    Some(&fret_core::UiValue::U64(id.0))
                );
            }
            Ok(())
        })
    }

    #[test]
    fn preview_picker_settles_its_request_in_the_next_host_batch() -> Result<()> {
        with_workbench_stack(|| {
            let (mut editor, _, _, mut preview) = HeadlessEditor::new()?;
            let size = [432, 400];
            let trigger = editor.app.preview.trigger;
            click(&mut editor, PREVIEW, &mut preview, trigger)?;
            editor.frame(PREVIEW, &mut preview, size, Duration::from_millis(200))?;
            assert_eq!(
                preview.tree.focused(),
                Some(labelled(&preview, "Search meshes")?)
            );
            editor.dispatch(PREVIEW, &mut preview, InputEvent::TextCommit("Sta".into()))?;
            key(
                &mut editor,
                PREVIEW,
                &mut preview,
                KeyCode::Arrow(NavDirection::Down),
                Default::default(),
            )?;

            let document = &editor.app.workspace.document;
            let revision = document.targets.preview.mesh_revision;
            let undo_count = document.history.undo_len();
            let input = frame_input(preview.root, size);
            let event = InputEvent::KeyDown {
                stroke: KeyStroke::logical(KeyCode::Enter, Default::default()),
                repeat: false,
            };
            preview.prepare_input_layout(
                PREVIEW,
                &event,
                input,
                &mut editor.text,
                editor.app.as_mut(),
            )?;
            let response = preview.controls.dispatch(
                &mut preview.tree,
                &mut preview.store,
                preview.root,
                event,
                Default::default(),
            );
            assert!(response.consumed);
            assert!(preview.store.has_pending_publication(&preview.tree));
            let document = &editor.app.workspace.document;
            assert_eq!(document.targets.preview.mesh_revision, revision);
            assert_eq!(document.history.undo_len(), undo_count);

            let commands = editor.frame(PREVIEW, &mut preview, size, Duration::ZERO)?;
            assert!(
                matches!(commands.as_slice(), [HostCommand::Redraw(SCENE)]),
                "{commands:?}"
            );
            editor.frame(PREVIEW, &mut preview, size, Duration::from_millis(200))?;
            let document = &editor.app.workspace.document;
            assert_eq!(document.targets.preview.mesh, "stage");
            assert_eq!(document.targets.preview.mesh_revision, revision + 1);
            assert_eq!(document.history.undo_len(), undo_count + 1);
            assert_eq!(
                super::super::get_str(&preview.store, "editor.preview_status"),
                Some("Stage")
            );
            assert!(
                !preview
                    .tree
                    .layers()
                    .contains(find(&preview, "asset-picker-panel")?)
            );
            Ok(())
        })
    }

    #[test]
    fn asset_grid_space_toggle_preserves_a_recycled_selection() -> Result<()> {
        with_workbench_stack(|| {
            use fret_core::UiValue;

            let (mut editor, mut scene, _, _) = HeadlessEditor::new()?;
            let inventory = (0_u64..160)
                .map(|index| {
                    let fields = [
                        ("id".into(), index.into()),
                        ("label".into(), format!("Test asset {index}").into()),
                        ("kind".into(), "Mesh".into()),
                    ];
                    UiValue::Object(std::sync::Arc::new(fields.into()))
                })
                .collect();
            super::super::set_value(
                &mut scene.store,
                "editor.asset_inventory",
                UiValue::List(inventory),
            );
            editor.frame(SCENE, &mut scene, SIZE, Duration::ZERO)?;
            let first = labelled(&scene, "Test asset 0")?;
            click(&mut editor, SCENE, &mut scene, first)?;
            assert_eq!(
                editor.app.workspace.assets.selection_value(),
                UiValue::List([0_u64.into()].into()),
            );

            let scroll = find(&scene, "assets-scroll")?;
            for _ in 0..3 {
                let [x, y] = scene.tree.scroll_offset(scroll);
                assert!(scene.tree.set_scroll_offset(scroll, [x, y + 122.0]));
                editor.frame(SCENE, &mut scene, SIZE, Duration::ZERO)?;
            }
            assert!(labelled(&scene, "Test asset 0").is_err());
            let listbox = find(&scene, "assets-listbox")?;
            assert_eq!(scene.tree.focused(), Some(listbox));
            key(
                &mut editor,
                SCENE,
                &mut scene,
                KeyCode::Home,
                Default::default(),
            )?;
            let collection = scene.controls.control(listbox).ok_or("asset collection")?;
            let second = scene
                .controls
                .collection(collection)
                .and_then(|collection| collection.highlighted_value())
                .and_then(UiValue::as_u64)
                .ok_or("no highlighted asset")?;
            assert_ne!(second, 0);
            for expected in [vec![0, second], vec![0]] {
                key(
                    &mut editor,
                    SCENE,
                    &mut scene,
                    KeyCode::Space,
                    Default::default(),
                )?;
                assert_eq!(
                    editor.app.workspace.assets.selection_value(),
                    UiValue::List(expected.into_iter().map(UiValue::from).collect()),
                );
            }
            Ok(())
        })
    }

    #[test]
    fn asset_grid_keyboard_selection_writes_back_the_full_selection() -> Result<()> {
        with_workbench_stack(|| {
            let (mut editor, mut scene, _, _) = HeadlessEditor::new()?;
            let stage = labelled(&scene, "Stage")?;
            let listbox = find(&scene, "assets-listbox")?;
            let stage_key = fret_grid::RowKey::Uint(STAGE.0);
            click(&mut editor, SCENE, &mut scene, stage)?;
            assert_eq!(scene.tree.focused(), Some(listbox));
            key(
                &mut editor,
                SCENE,
                &mut scene,
                KeyCode::Arrow(NavDirection::Down),
                Default::default(),
            )?;
            let active = scene
                .tree
                .semantic_node(listbox)
                .and_then(|node| node.active_descendant)
                .ok_or("missing active asset after ArrowDown")?;
            assert_ne!(active, stage);
            key(
                &mut editor,
                SCENE,
                &mut scene,
                KeyCode::Space,
                Default::default(),
            )?;
            let grid = &editor.app.workspace.assets.grid;
            assert_eq!(grid.selected().iter().count(), 2);
            assert!(grid.selected().contains(&stage_key));
            assert!(
                scene
                    .tree
                    .pseudo_state(active)
                    .contains(fret_core::PseudoState::SELECTED)
            );

            key(
                &mut editor,
                SCENE,
                &mut scene,
                KeyCode::Space,
                Default::default(),
            )?;
            let grid = &editor.app.workspace.assets.grid;
            assert_eq!(grid.selected().iter().count(), 1);
            assert!(grid.selected().contains(&stage_key));
            assert!(
                !scene
                    .tree
                    .pseudo_state(active)
                    .contains(fret_core::PseudoState::SELECTED)
            );
            Ok(())
        })
    }

    #[test]
    fn inspector_numeric_accessibility_actions_are_undoable() -> Result<()> {
        with_workbench_stack(|| {
            use accesskit::{Action, ActionData, ActionRequest, TreeId};
            use fret_a11y::{Accessibility, GraftTarget};

            let (mut editor, mut scene, _, _) = HeadlessEditor::new()?;
            let mut bridge = Accessibility::default();
            bridge.set_active(true);
            let state = |editor: &HeadlessEditor| {
                let document = &editor.app.workspace.document;
                (document.targets.objects[0].size, document.history.cursor())
            };
            let (initial, _) = state(&editor);
            for (index, (action, data, expected)) in [
                (Action::Increment, None, initial + 0.01),
                (Action::SetValue, Some(ActionData::NumericValue(1.75)), 1.75),
                (Action::Decrement, None, 1.74),
            ]
            .into_iter()
            .enumerate()
            {
                let input = field(&scene, "Size", "input")?;
                let _ = bridge.update(
                    &scene.tree,
                    scene.root,
                    &mut editor.text,
                    GraftTarget {
                        tree_id: TreeId::ROOT,
                        scale: 1.0,
                    },
                );
                let target_node = bridge
                    .published_id(input)
                    .ok_or("Inspector input absent in AccessKit")?;
                assert!(
                    scene.accessibility_action(
                        SCENE,
                        editor.app.as_mut(),
                        &bridge,
                        ActionRequest {
                            action,
                            target_tree: TreeId::ROOT,
                            target_node,
                            data,
                        }
                    ),
                    "{action:?}"
                );
                scene.settle_input_with_app(
                    editor.app.as_mut(),
                    &mut Default::default(),
                    (HostWindowId::PRIMARY, SCENE),
                    None,
                    &mut InputResponse::default(),
                    &mut editor.text,
                );
                editor.frame(SCENE, &mut scene, SIZE, Duration::ZERO)?;
                let (value, cursor) = state(&editor);
                assert!((value - expected).abs() < 1e-6, "{action:?}: {value}");
                assert_eq!(cursor, index + 1);
            }

            for expected in [1.75, initial + 0.01, initial] {
                key(
                    &mut editor,
                    SCENE,
                    &mut scene,
                    KeyCode::Character("z".into()),
                    primary(),
                )?;
                assert!((state(&editor).0 - expected).abs() < 1e-6);
            }
            assert_eq!(state(&editor).1, 0);
            Ok(())
        })
    }

    #[test]
    fn outliner_drag_hover_expands_after_500_ms_of_dwell() -> Result<()> {
        with_workbench_stack(|| {
            let (mut editor, mut scene, _, _) = HeadlessEditor::new()?;
            editor.frame(SCENE, &mut scene, SIZE, Duration::from_millis(1_200))?;
            let row = |editor: &HeadlessEditor, key| {
                editor
                    .app
                    .workspace
                    .hierarchy
                    .row(key)
                    .ok_or("Outliner row")
            };
            let expanded = |editor: &HeadlessEditor| {
                editor
                    .app
                    .workspace
                    .hierarchy
                    .view()
                    .row(&RowKey::Uint(10).focus_key())
                    .unwrap()
                    .expanded
            };
            let fold = editor
                .app
                .workspace
                .hierarchy
                .row_part(&RowKey::Uint(10), "trigger")
                .ok_or("Disclosure")?;
            click(&mut editor, SCENE, &mut scene, fold)?;
            assert!(!expanded(&editor));

            let start = center(&scene, row(&editor, 1)?);
            let target = row(&editor, 10)?;
            let end = center(&scene, target);
            point(
                &mut editor,
                SCENE,
                &mut scene,
                PointerPhase::Down(PointerButton::Primary),
                start,
            )?;
            point(
                &mut editor,
                SCENE,
                &mut scene,
                PointerPhase::Move([end[0] - start[0], end[1] - start[1]]),
                end,
            )?;
            assert_eq!(
                scene.tree.drag_over(),
                Some((target, fret_core::input::DropZone::Inside))
            );
            editor.frame(SCENE, &mut scene, SIZE, Duration::from_millis(499))?;
            assert!(!expanded(&editor));
            editor.frame(SCENE, &mut scene, SIZE, Duration::from_millis(1))?;
            assert!(expanded(&editor));
            Ok(())
        })
    }

    #[test]
    fn workbench_workflow() -> Result<()> {
        with_workbench_stack(run_workbench_workflow)
    }

    #[test]
    fn workbench_outliner_range_selection() -> Result<()> {
        with_workbench_stack(|| {
            let (mut editor, mut scene, _, _) = HeadlessEditor::new()?;
            outliner_workflow(&mut editor, &mut scene)?;
            let extended = [TargetId(0), TargetId(1), TargetId(2)];
            let single = [TargetId(3)];
            for (shift, expected) in [(true, extended.as_slice()), (false, single.as_slice())] {
                key(
                    &mut editor,
                    SCENE,
                    &mut scene,
                    KeyCode::Arrow(NavDirection::Down),
                    Modifiers {
                        shift,
                        ..Default::default()
                    },
                )?;
                assert_eq!(editor.app.workspace.selected.as_slice(), expected);
            }
            Ok(())
        })
    }

    fn run_workbench_workflow() -> Result<()> {
        let (mut editor, mut scene, mut logs, mut preview) = HeadlessEditor::new()?;
        outliner_workflow(&mut editor, &mut scene)?;
        inspector_workflow(&mut editor, &mut scene)?;
        asset_transfer(&mut editor, &mut scene, &mut preview)?;
        command_and_diagnostics_workflow(&mut editor, &mut scene, &mut logs)
    }

    fn outliner_workflow(editor: &mut HeadlessEditor, scene: &mut HostedSurface) -> Result<()> {
        keyed_click(editor, SCENE, scene, "outline-search")?;
        enter(editor, SCENE, scene, "Sector 0001")?;
        assert_eq!(
            editor.app.workspace.hierarchy.view().visible_keys().count(),
            1
        );
        let label = editor
            .app
            .workspace
            .hierarchy
            .row_part(&RowKey::Uint(0), "label")
            .ok_or("Missing row text")?;
        let Some(fret_core::NodeKind::RichText(highlight)) = scene.tree.kind(label) else {
            return Err("Filtered row is missing highlight spans".into());
        };
        assert_eq!(highlight.text.as_str(), "Sector 0001");
        assert!(!highlight.spans.is_empty());
        click(editor, SCENE, scene, label)?;
        key(
            editor,
            SCENE,
            scene,
            KeyCode::Function(2),
            Default::default(),
        )?;
        assert_eq!(scene.tree.focused(), Some(labelled(scene, "Object name")?));
        enter(editor, SCENE, scene, "Hero sector")?;
        assert_eq!(
            editor.app.workspace.document.targets.objects[0].name,
            "Hero sector"
        );
        keyed_click(editor, SCENE, scene, "outline-search")?;
        key(
            editor,
            SCENE,
            scene,
            KeyCode::Character("a".into()),
            primary(),
        )?;
        key(editor, SCENE, scene, KeyCode::Backspace, Default::default())?;
        assert!(editor.app.workspace.hierarchy.view().visible_keys().count() > 1);
        let label = editor
            .app
            .workspace
            .hierarchy
            .row_part(&RowKey::Uint(0), "label")
            .ok_or("Missing restored row text")?;
        click(editor, SCENE, scene, label)?;
        assert_eq!(
            scene.tree.focused(),
            Some(editor.app.workspace.hierarchy.outline)
        );
        let stroke = KeyStroke::logical(
            KeyCode::Arrow(NavDirection::Down),
            Modifiers {
                shift: true,
                ..Default::default()
            },
        );
        let (response, _) = editor.dispatch(
            SCENE,
            scene,
            InputEvent::KeyDown {
                stroke: stroke.clone(),
                repeat: false,
            },
        )?;
        assert!(response.consumed);
        let hierarchy = &editor.app.workspace.hierarchy;
        assert_eq!(hierarchy.active_key(&scene.tree), Some(&RowKey::Uint(1)));
        for index in [0, 1] {
            let row = hierarchy.row(index).ok_or("Range row is missing")?;
            assert!(scene.tree.pseudo_state(row).contains(PseudoState::SELECTED));
        }
        assert_eq!(editor.app.workspace.selected, [TargetId(0), TargetId(1)]);
        assert_eq!(editor.app.workspace.active, 1);
        editor.dispatch(SCENE, scene, InputEvent::KeyUp { stroke })?;

        Ok(())
    }

    fn inspector_workflow(editor: &mut HeadlessEditor, scene: &mut HostedSurface) -> Result<()> {
        let size_pair = |editor: &HeadlessEditor| {
            [0, 1].map(|i| editor.app.workspace.document.targets.objects[i].size)
        };
        let before = size_pair(editor);
        let input = field(scene, "Size", "input")?;
        assert_eq!(
            scene
                .tree
                .semantic_node(input)
                .and_then(|node| node.placeholder)
                .as_deref(),
            Some("—")
        );
        let handle = field(scene, "Size", "handle")?;
        let p = center(scene, handle);
        point(
            editor,
            SCENE,
            scene,
            PointerPhase::Down(PointerButton::Primary),
            p,
        )?;
        let q = [p[0] + 16.0, p[1]];
        point(editor, SCENE, scene, PointerPhase::Move([16.0, 0.0]), q)?;
        point(
            editor,
            SCENE,
            scene,
            PointerPhase::Up(PointerButton::Primary),
            q,
        )?;
        let [a, b] = size_pair(editor);
        let [initial_a, initial_b] = before;
        assert!(a > initial_a && b > initial_b);
        assert!(((a - initial_a) - (b - initial_b)).abs() < 1e-6);

        let add = labelled(scene, "Add list item")?;
        click(editor, SCENE, scene, add)?;
        for object in &editor.app.workspace.document.targets.objects[..2] {
            assert_eq!(
                object
                    .get_field(model::LOD_DISTANCES)
                    .and_then(|v| v.as_list().map(<[_]>::len)),
                Some(3)
            );
        }
        let add = labelled(scene, "Add map entry")?;
        click(editor, SCENE, scene, add)?;
        let draft = find(scene, "map-key-edit")?;
        click(editor, SCENE, scene, draft)?;
        enter(editor, SCENE, scene, "surface")?;
        for object in &editor.app.workspace.document.targets.objects[..2] {
            assert!(
                object
                    .get_field(model::METADATA)
                    .is_some_and(|v| v.as_object().is_some_and(|map| map.contains_key("surface")))
            );
        }

        let tints = |editor: &HeadlessEditor| {
            [0, 1].map(|i| editor.app.workspace.document.targets.objects[i].tint)
        };
        let before_tint = tints(editor);
        keyed_click(editor, SCENE, scene, "tint-swatch")?;
        let panel = find(scene, "color-picker-panel")?;
        assert!(scene.tree.layers().contains(panel));
        editor.frame(SCENE, scene, SIZE, Duration::from_millis(200))?;
        keyed_click(editor, SCENE, scene, "color-picker-okhsl")?;
        keyed_click(editor, SCENE, scene, "color-picker-ev")?;
        enter(editor, SCENE, scene, "3")?;
        for tint in tints(editor) {
            assert!(tint.r.max(tint.g).max(tint.b) > 1.0);
        }
        keyed_click(editor, SCENE, scene, "color-picker-close")?;
        key(
            editor,
            SCENE,
            scene,
            KeyCode::Character("z".into()),
            primary(),
        )?;
        assert_eq!(tints(editor), before_tint);

        Ok(())
    }

    fn asset_transfer(
        editor: &mut HeadlessEditor,
        scene: &mut HostedSurface,
        preview: &mut HostedSurface,
    ) -> Result<()> {
        let asset = labelled(scene, "Stage")?;
        let p = center(scene, asset);
        point(
            editor,
            SCENE,
            scene,
            PointerPhase::Down(PointerButton::Primary),
            p,
        )?;
        point(
            editor,
            SCENE,
            scene,
            PointerPhase::Move([12.0, 0.0]),
            [p[0] + 12.0, p[1]],
        )?;
        let session = scene
            .tree
            .take_drag_session()
            .ok_or("Asset drag did not start")?;
        assert_eq!(session.payload().handles.as_slice(), [STAGE.0]);
        editor.frame(PREVIEW, preview, [432, 400], Duration::ZERO)?;
        let asset_target = editor.app.preview.trigger;
        let p = center(preview, asset_target);
        assert!(
            preview
                .tree
                .resume_drag_session(preview.root, session, p)
                .is_ok()
        );
        point(
            editor,
            PREVIEW,
            preview,
            PointerPhase::Up(PointerButton::Primary),
            p,
        )?;
        let workspace = &editor.app.workspace;
        let asset = workspace
            .studio
            .catalog
            .by_reference(&workspace.document.targets.preview.mesh)
            .ok_or("Preview mesh is missing from the asset catalog")?;
        assert_eq!(asset.id, STAGE);

        Ok(())
    }

    fn command_and_diagnostics_workflow(
        editor: &mut HeadlessEditor,
        scene: &mut HostedSurface,
        logs: &mut HostedSurface,
    ) -> Result<()> {
        let commands = palette(editor, scene, "Log Console")?;
        assert!(
            commands
                .iter()
                .any(|command| matches!(command, HostCommand::Show(CONSOLE)))
        );
        let panel = editor.app.console.rows.panel;
        let p = center(logs, panel);
        point(
            editor,
            CONSOLE,
            logs,
            PointerPhase::Wheel([0.0, -120.0], Default::default()),
            p,
        )?;
        keyed_click(editor, CONSOLE, logs, "append")?;
        let unread = labelled(logs, "1 new")?;
        click(editor, CONSOLE, logs, unread)?;
        assert!(labelled(logs, "1 new").is_err());

        palette(editor, scene, "Inspect UI")?;
        assert!(editor.app.workspace.diagnostics.tools.is_open());
        use fret_core::semantics::SemanticsFlags;
        use fret_devtools::DevToolsView;
        keyed_click(editor, SCENE, scene, "show_elements")?;
        for view in [
            DevToolsView::Style,
            DevToolsView::Store,
            DevToolsView::Events,
        ] {
            key(editor, SCENE, scene, KeyCode::Tab, Default::default())?;
            key(editor, SCENE, scene, KeyCode::Enter, Default::default())?;
            let tools = &editor.app.workspace.diagnostics.tools;
            assert_eq!(tools.view(), Some(view));
            let parts = tools.parts().unwrap();
            for pane in DevToolsView::ALL {
                assert_eq!(
                    scene
                        .tree
                        .semantic_flags(parts.pane(pane))
                        .contains(SemanticsFlags::HIDDEN),
                    pane != view
                );
            }
        }
        assert_eq!(
            editor.app.workspace.diagnostics.tools.view(),
            Some(DevToolsView::Events)
        );
        let tap = editor
            .app
            .workspace
            .diagnostics
            .tools
            .event_tap()
            .ok_or("DevTools event tap is closed")?;
        use fret_devtools::EventFilter;
        for filter in [
            EventFilter::Input,
            EventFilter::Routing,
            EventFilter::Action,
        ] {
            assert!(tap.records(filter).next().is_some(), "{filter:?}");
        }
        Ok(())
    }

    fn palette(
        editor: &mut HeadlessEditor,
        scene: &mut HostedSurface,
        command: &str,
    ) -> Result<Vec<HostCommand>> {
        open_palette(editor, scene)?;
        let panel = super::super::palette::panel(scene).ok_or("Missing palette panel")?;
        assert!(scene.tree.layers().contains(panel));
        assert!(
            !scene
                .tree
                .pseudo_state(panel)
                .contains(PseudoState::EXITING)
        );
        editor.frame(SCENE, scene, SIZE, Duration::from_millis(150))?;
        let search = palette_search(scene)?;
        assert_eq!(scene.tree.focused(), Some(search));
        let commands = enter(editor, SCENE, scene, command)?;
        assert!(
            scene.tree.layer_surface(panel).is_none()
                || scene
                    .tree
                    .pseudo_state(panel)
                    .contains(PseudoState::EXITING)
        );
        Ok(commands)
    }

    fn open_palette(editor: &mut HeadlessEditor, scene: &mut HostedSurface) -> Result<()> {
        let mut modifiers = primary();
        modifiers.shift = true;
        key(
            editor,
            SCENE,
            scene,
            KeyCode::Character("p".into()),
            modifiers,
        )?;
        Ok(())
    }

    fn palette_search(scene: &HostedSurface) -> Result<NodeId> {
        super::super::palette::control(scene)
            .and_then(|state| state.part(fret_base::PartId("input")))
            .ok_or_else(|| "Missing palette query".into())
    }

    #[test]
    fn palette_reopen_reverses_exit_and_routes_only_to_the_new_target() -> Result<()> {
        use fret_core::{ChangeSource, CommandDescriptor, EventKind, SeatId, UiAction, UiValue};

        with_workbench_stack(|| {
            let (mut editor, mut scene, _, _) = HeadlessEditor::new()?;
            let [first, second] =
                [0, 1].map(|index| editor.app.workspace.hierarchy.row(index).unwrap());
            let panel = super::super::palette::panel(&scene).ok_or("Missing palette panel")?;
            let search = palette_search(&scene)?;
            let action = scene
                .store
                .action_interner_mut()
                .intern("test.inspect_target");
            scene.tree.commands_mut().register(
                CommandDescriptor::new(action, "Check target").with_argument_resolver(
                    move |_, context| match context.target() {
                        target if target == first => Some(UiValue::I64(0)),
                        target if target == second => Some(UiValue::I64(1)),
                        _ => None,
                    },
                ),
            );
            assert!(scene.tree.set_focus_in(scene.root, first));
            open_palette(&mut editor, &mut scene)?;
            let first_context = scene
                .tree
                .layer_command_context(panel, SeatId::PRIMARY)
                .unwrap()
                .clone();
            assert_eq!(first_context.target(), first);
            editor.frame(SCENE, &mut scene, SIZE, Duration::from_millis(150))?;
            let exit_end = scene
                .store
                .action_interner_mut()
                .intern("test.palette_exit_end");
            scene
                .tree
                .set_event_actions(panel, &[(EventKind::AnimationEnd, exit_end)]);
            key(
                &mut editor,
                SCENE,
                &mut scene,
                KeyCode::Escape,
                Modifiers::default(),
            )?;
            let exit_epoch = scene.tree.transition_epoch(panel).unwrap();
            editor.frame(SCENE, &mut scene, SIZE, Duration::from_millis(45))?;
            assert!(scene.tree.set_focus_in(scene.root, second));
            let exiting_opacity = scene.tree.style(panel).unwrap().opacity;
            assert!(exiting_opacity > 0.0 && exiting_opacity < 1.0);
            assert!(
                scene
                    .tree
                    .pseudo_state(panel)
                    .contains(PseudoState::EXITING)
            );

            open_palette(&mut editor, &mut scene)?;
            assert_eq!(
                scene
                    .tree
                    .layer_command_context(panel, SeatId::PRIMARY)
                    .unwrap()
                    .target(),
                second
            );
            assert!(!scene.tree.execute_overlay_command(
                panel,
                action,
                &first_context,
                None,
                ChangeSource::Keyboard
            ));
            assert_eq!(scene.tree.focused(), Some(search));
            assert!(
                !scene
                    .tree
                    .pseudo_state(panel)
                    .contains(PseudoState::EXITING)
            );
            assert_ne!(scene.tree.transition_epoch(panel), Some(exit_epoch));
            assert!((scene.tree.style(panel).unwrap().opacity - exiting_opacity).abs() < 0.001);
            editor.frame(SCENE, &mut scene, SIZE, Duration::from_millis(65))?;
            assert_eq!(scene.tree.layer_surface(panel), Some(scene.root));
            assert!(scene.tree.style(panel).unwrap().opacity > exiting_opacity);
            assert!(!scene.tree.pending_actions().iter().any(|event| {
                matches!(event, UiAction::Trigger { action, .. } if *action == exit_end)
            }));

            editor.dispatch(
                SCENE,
                &mut scene,
                InputEvent::TextCommit("Check target".into()),
            )?;
            let submit = InputEvent::KeyDown {
                stroke: KeyStroke::logical(KeyCode::Enter, Modifiers::default()),
                repeat: false,
            };
            assert!(
                scene
                    .controls
                    .dispatch(
                        &mut scene.tree,
                        &mut scene.store,
                        scene.root,
                        submit,
                        Default::default()
                    )
                    .consumed
            );
            scene
                .store
                .resolve_authored_events(&mut scene.tree, |_, _, _| false);
            let submitted: Vec<_> = scene.tree.drain_actions().collect();
            let select_id = scene
                .store
                .action_interner_mut()
                .intern("editor.palette_select");
            let submit_id = scene
                .store
                .action_interner_mut()
                .intern("editor.palette_submit");
            let [submission] = submitted
                .iter()
                .filter(|event| {
                    matches!(
                        event,
                        UiAction::Trigger { action, .. }
                            if *action == select_id || *action == submit_id
                    )
                })
                .collect::<Vec<_>>()
                .try_into()
                .unwrap();
            assert!(super::super::palette::handle(&mut scene, submission));
            let [invocation] = scene.tree.drain_actions().filter(|event| {
                matches!(event, UiAction::Trigger { action: emitted, .. } if *emitted == action)
            }).collect::<Vec<_>>().try_into().unwrap();
            assert!(
                matches!(invocation, UiAction::Trigger { source, payload: Some(UiValue::I64(1)), command_context: Some(context), .. }
                if source == second && context.target() == second)
            );
            Ok(())
        })
    }

    #[test]
    fn workbench_docking() -> Result<()> {
        with_workbench_stack(dock_workflow)
    }

    #[test]
    fn editor_workspace_document_round_trips_external_keys() -> Result<()> {
        let (mut original, items) = editor_workspace(None)?;
        let docking::PaneItems {
            scene,
            console,
            preview,
        } = items;
        let (mut dock, keys) = docking::read_document(&original.snapshot_workspace()?)?;
        let mut chrome = DockChromeState::new();
        let bounds = LogicalRect::new(0.0, 0.0, f64::from(SIZE[0]), f64::from(SIZE[1]))?;
        let initial = dock_frame(&dock, &mut chrome, bounds)?;
        assert_eq!(docking::presented_floating(&initial, scene), Some(false));
        assert_eq!(docking::presented_floating(&initial, console), None);

        let loc = dock.item_location(preview).ok_or("Preview missing")?;
        dock.float_source(
            DragSource::Tab {
                tabs: loc.node,
                key: TabKey::Item(preview),
            },
            docking::SURFACE,
            LogicalRect::new(140.0, 90.0, 420.0, 300.0)?,
            None,
        )?;
        dock.activate_item(console)?;
        let changed = dock_frame(&dock, &mut chrome, bounds)?;
        let floating =
            docking::contained_frame(&changed, preview).ok_or("Preview did not float")?;
        assert_eq!(docking::presented_floating(&changed, scene), None);
        assert_eq!(docking::presented_floating(&changed, console), Some(false));

        let json = dock
            .save_document(&keys, None)?
            .to_json_pretty()?
            .into_bytes();
        let (mut restored_host, restored_items) = editor_workspace(Some(&json))?;
        let (restored_dock, restored_keys) =
            docking::read_document(&restored_host.snapshot_workspace()?)?;
        assert_eq!(
            restored_keys.id_of(&ExternalKey::from("scene")),
            Some(restored_items.scene)
        );
        assert_eq!(
            restored_keys.id_of(&ExternalKey::from("console")),
            Some(restored_items.console)
        );
        assert_eq!(
            restored_keys.id_of(&ExternalKey::from("preview")),
            Some(restored_items.preview)
        );

        let mut restored_chrome = DockChromeState::new();
        let settled = dock_frame(&restored_dock, &mut restored_chrome, bounds)?;
        assert_eq!(
            docking::presented_floating(&settled, restored_items.scene),
            None
        );
        assert_eq!(
            docking::presented_floating(&settled, restored_items.console),
            Some(false)
        );
        assert!(docking::shares_tab_group(
            &settled,
            restored_items.scene,
            restored_items.console
        ));
        let restored_float = docking::contained_frame(&settled, restored_items.preview)
            .ok_or("Preview was not restored as a float")?;
        assert_eq!(restored_float.outer_bounds, floating.outer_bounds);
        Ok(())
    }

    fn editor_workspace(json: Option<&[u8]>) -> Result<(HostSession, docking::PaneItems)> {
        use fret_core::behaviors::KeepLifecycle;

        let pane = || {
            let mut tree = fret_core::UiTree::new();
            let root = tree.spawn(fret_core::NodeKind::Box, fret_core::NodeStyle::default());
            HostedSurface::new(tree, fret_data::DataStore::new(), Default::default(), root)
        };
        let mut host = HostSession::new(config("Fret Editor", SIZE), pane());
        assert!(host.add_tab(CONSOLE, pane(), KeepLifecycle::Keep));
        assert!(host.add_tab(PREVIEW, pane(), KeepLifecycle::Keep));
        let items = docking::install_workspace(&mut host, json)?;
        Ok((host, items))
    }

    fn dock_workflow() -> Result<()> {
        let (mut editor, _, mut logs, _) = HeadlessEditor::new()?;
        let (mut workspace, items) = editor_workspace(None)?;
        let docking::PaneItems {
            scene,
            console,
            preview,
        } = items;
        editor.app.dock_items = Some(items);
        let (mut dock, _keys) = docking::read_document(&workspace.snapshot_workspace()?)?;
        let mut chrome = DockChromeState::new();
        let mut input = DockInputController::new();
        let metrics = StaticMetrics::default();
        let bounds = LogicalRect::new(0.0, 0.0, f64::from(SIZE[0]), f64::from(SIZE[1]))?;
        let initial = dock_frame(&dock, &mut chrome, bounds)?;
        assert_eq!(docking::presented_floating(&initial, scene), Some(false));
        assert_eq!(docking::presented_floating(&initial, console), None);
        let start = tab_center(&initial, console)?;
        let scene_center = dock_center(
            initial
                .layout()
                .all_panes()
                .next()
                .ok_or("Scene pane missing")?
                .layout_bounds,
        )?;

        // Candidate solve with shifted bounds does not invalidate committed hit geometry.
        let mut alt_chrome = DockChromeState::new();
        let _uncommitted = dock_frame(
            &dock,
            &mut alt_chrome,
            LogicalRect::new(250.0, 0.0, 1030.0, 760.0)?,
        )?;

        input.pointer_down(
            &mut dock,
            &mut chrome,
            &initial,
            start,
            PointerButton::Primary,
            PointerClearance::Unobstructed,
            &metrics,
        )?;
        input.pointer_move(
            &mut dock,
            &mut chrome,
            &initial,
            scene_center,
            DragModifiers::default(),
            Duration::from_millis(16),
            &metrics,
        )?;
        let drag = dock_frame(&dock, &mut chrome, bounds)?;
        assert!(drag.layout().overlay.is_some());
        assert!(input.has_active_gesture(&dock));
        assert!(input.cancel(&mut dock, &mut chrome));
        input.pointer_up(
            &mut dock,
            &mut chrome,
            &initial,
            scene_center,
            PointerButton::Primary,
            &metrics,
        )?;
        let canceled = dock_frame(&dock, &mut chrome, bounds)?;
        assert!(!input.has_active_gesture(&dock));
        assert!(canceled.layout().overlay.is_none());
        assert_eq!(canceled.layout().all_splitters().count(), 0);

        let start = tab_center(&canceled, console)?;
        input.pointer_down(
            &mut dock,
            &mut chrome,
            &canceled,
            start,
            PointerButton::Primary,
            PointerClearance::Unobstructed,
            &metrics,
        )?;
        input.pointer_move(
            &mut dock,
            &mut chrome,
            &canceled,
            scene_center,
            DragModifiers::default(),
            Duration::from_millis(32),
            &metrics,
        )?;
        let drag = dock_frame(&dock, &mut chrome, bounds)?;
        let right = dock_center(
            drag.layout()
                .overlay
                .as_ref()
                .ok_or("Drag overlay missing")?
                .guide_clusters
                .iter()
                .flat_map(|cluster| &cluster.buttons)
                .find(|button| button.zone == DropZone::Right)
                .ok_or("Right split guide missing")?
                .bounds,
        )?;
        input.pointer_move(
            &mut dock,
            &mut chrome,
            &drag,
            right,
            DragModifiers::default(),
            Duration::from_millis(48),
            &metrics,
        )?;
        let _ = dock_frame(&dock, &mut chrome, bounds)?;
        input.pointer_up(
            &mut dock,
            &mut chrome,
            &drag,
            right,
            PointerButton::Primary,
            &metrics,
        )?;
        let split = dock_frame(&dock, &mut chrome, bounds)?;
        assert_eq!(split.layout().all_splitters().count(), 1);
        assert_eq!(docking::presented_floating(&split, scene), Some(false));
        assert_eq!(docking::presented_floating(&split, console), Some(false));

        editor.app.dock_presented(PRIMARY, &split);
        assert!(
            keyed_click(&mut editor, CONSOLE, &mut logs, "console_window")?
                .iter()
                .any(|command| matches!(command, HostCommand::FloatPane(CONSOLE)))
        );
        editor.app.console.rows.offset = 1_250.0;
        let console_loc = dock.item_location(console).ok_or("Console missing")?;
        let console_source = if console_loc.tab_index.is_some() {
            DragSource::Tab {
                tabs: console_loc.node,
                key: TabKey::Item(console),
            }
        } else {
            DragSource::Pane(console_loc.node)
        };
        let _fl_id = dock.float_source(
            console_source,
            docking::SURFACE,
            LogicalRect::new(160.0, 100.0, 480.0, 320.0)?,
            None,
        )?;
        let floating = dock_frame(&dock, &mut chrome, bounds)?;
        assert_eq!(floating.layout().contained.len(), 1);
        assert_eq!(docking::presented_floating(&floating, console), Some(true));
        assert_eq!(docking::presented_floating(&floating, scene), Some(false));
        editor.app.dock_presented(PRIMARY, &floating);
        let float_pane = floating
            .layout()
            .all_panes()
            .find(|pane| pane.item == console)
            .ok_or("Floating console missing")?
            .layout_bounds;
        editor.frame(
            CONSOLE,
            &mut logs,
            [float_pane.width() as u32, float_pane.height() as u32],
            Duration::ZERO,
        )?;
        assert_eq!(editor.app.console.rows.offset, 1_250.0);
        assert!(
            keyed_click(&mut editor, CONSOLE, &mut logs, "console_window")?
                .iter()
                .any(|command| matches!(command, HostCommand::DockPane(CONSOLE)))
        );

        let scene_node = dock.item_location(scene).ok_or("Scene missing")?.node;
        dock.remove_item(console)?;
        let _ = dock.drain_events();
        dock.add_item(console, scene_node, DropZone::Center, None)?;
        dock.activate_item(console)?;
        let returned = dock_frame(&dock, &mut chrome, bounds)?;
        editor.app.dock_presented(PRIMARY, &returned);
        assert!(returned.layout().contained.is_empty());
        assert_eq!(docking::presented_floating(&returned, console), Some(false));
        assert!(docking::shares_tab_group(&returned, scene, console));
        editor.frame(CONSOLE, &mut logs, SIZE, Duration::ZERO)?;
        assert_eq!(editor.app.console.rows.offset, 1_250.0);

        let smoke = SmokeRun::new(SmokeMode::Drag, logs.root, None);
        smoke.step.set(Smoke::Docked);
        editor.app.smoke = Some(smoke.clone());
        editor.frame(CONSOLE, &mut logs, SIZE, Duration::ZERO)?;
        editor.app.dock_presented(PRIMARY, &returned);
        let Smoke::Floating { offset } = smoke.step.get() else {
            return Err(
                "Drag smoke did not see rendered Console glyphs in the docked frame".into(),
            );
        };

        let console_tab = tab_center(&returned, console)?;
        let float_point = LogicalPoint::new(300.0, 225.0)?;
        let suppress = DragModifiers {
            suppress_docking: true,
            preserve_group_as_layout_tab: false,
        };
        input.pointer_down(
            &mut dock,
            &mut chrome,
            &returned,
            console_tab,
            PointerButton::Primary,
            PointerClearance::Unobstructed,
            &metrics,
        )?;
        input.pointer_move(
            &mut dock,
            &mut chrome,
            &returned,
            float_point,
            suppress,
            Duration::from_millis(64),
            &metrics,
        )?;
        let float_preview = dock_frame(&dock, &mut chrome, bounds)?;
        editor.app.dock_presented(PRIMARY, &float_preview);
        assert_eq!(smoke.step.get(), Smoke::Floating { offset });
        input.pointer_up(
            &mut dock,
            &mut chrome,
            &float_preview,
            float_point,
            PointerButton::Primary,
            &metrics,
        )?;
        let floated = dock_frame(&dock, &mut chrome, bounds)?;
        assert_eq!(docking::presented_floating(&floated, console), Some(true));
        let float =
            docking::contained_frame(&floated, console).ok_or("Floating Console missing")?;
        editor.frame(
            CONSOLE,
            &mut logs,
            [
                float.content_bounds.width() as u32,
                float.content_bounds.height() as u32,
            ],
            Duration::ZERO,
        )?;
        editor.app.dock_presented(PRIMARY, &floated);
        assert_eq!(smoke.step.get(), Smoke::Returning { offset });
        let floating_tab =
            tab_center(&floated, console).or_else(|_| dock_center(float.title_bounds))?;
        input.pointer_down(
            &mut dock,
            &mut chrome,
            &floated,
            floating_tab,
            PointerButton::Primary,
            PointerClearance::Unobstructed,
            &metrics,
        )?;
        input.pointer_move(
            &mut dock,
            &mut chrome,
            &floated,
            scene_center,
            DragModifiers::default(),
            Duration::from_millis(80),
            &metrics,
        )?;
        let dragging = dock_frame(&dock, &mut chrome, bounds)?;
        let center_guide = dock_center(
            dragging
                .layout()
                .overlay
                .as_ref()
                .ok_or("Returning overlay missing")?
                .guide_clusters
                .iter()
                .flat_map(|cluster| &cluster.buttons)
                .find(|button| button.zone == DropZone::Center)
                .ok_or("Center docking guide missing")?
                .bounds,
        )?;
        input.pointer_move(
            &mut dock,
            &mut chrome,
            &dragging,
            center_guide,
            DragModifiers::default(),
            Duration::from_millis(96),
            &metrics,
        )?;
        let merge_preview = dock_frame(&dock, &mut chrome, bounds)?;
        editor.app.dock_presented(PRIMARY, &merge_preview);
        assert_eq!(smoke.step.get(), Smoke::Returning { offset });
        input.pointer_up(
            &mut dock,
            &mut chrome,
            &merge_preview,
            center_guide,
            PointerButton::Primary,
            &metrics,
        )?;
        let redocked = dock_frame(&dock, &mut chrome, bounds)?;
        assert!(redocked.layout().contained.is_empty());
        assert_eq!(docking::presented_floating(&redocked, console), Some(false));
        assert!(
            docking::shares_tab_group(&redocked, scene, console),
            "The center-guide drop must put Console directly beside Scene in the tab strip"
        );
        editor.frame(CONSOLE, &mut logs, SIZE, Duration::ZERO)?;
        editor.app.dock_presented(PRIMARY, &redocked);
        assert_eq!(smoke.step.get(), Smoke::Complete);

        assert!(editor.app.workspace.document.toggle_visibility(0)?);
        for decision in [CloseDecision::Cancel, CloseDecision::Allow] {
            let CloseOutcome::Pending(plan) = dock.request_close(CloseScope::Item(preview))? else {
                return Err("Preview close plan missing".into());
            };
            let [item] = plan.pending_items.as_slice() else {
                return Err("Expected one Preview close decision".into());
            };
            assert_eq!(item.item, preview);
            assert_eq!(
                editor.app.close_decision(&[PREVIEW], CloseReason::Window),
                decision
            );
            let close = if decision == CloseDecision::Allow {
                DockCloseDecision::Approve
            } else {
                DockCloseDecision::Veto
            };
            let _ = dock.resolve_close(item.token, close);
            let settled = dock_frame(&dock, &mut chrome, bounds)?;
            assert_eq!(
                settled.tabs().iter().any(|tab| tab.item == Some(preview)),
                decision == CloseDecision::Cancel
            );
            editor.app.workspace.document.history.mark_saved();
        }
        Ok(())
    }

    fn dock_frame(
        dock: &Dockspace,
        chrome: &mut DockChromeState,
        bounds: LogicalRect,
    ) -> Result<SolvedSurface> {
        let mut text = TextLayoutCache::new();
        let mut titles = TabTextNodes::new();
        let text_style = fret_core::text::TextStyle::default();
        let style = text_style.resolve(Direction::Ltr, None, 16.0);
        let mut measurer = TabLabelMeasurer::new(&mut text, &mut titles, style, 1.0);
        Ok(chrome.solve(
            dock,
            docking::SURFACE,
            bounds,
            LayoutDirection::Ltr,
            &StaticMetrics::default(),
            &mut measurer,
        )?)
    }

    fn tab_center(surface: &SolvedSurface, item: dockspace::ItemId) -> Result<LogicalPoint> {
        let tab = surface
            .tabs()
            .iter()
            .find(|tab| tab.item == Some(item))
            .ok_or("Dock tab missing")?;
        Ok(LogicalPoint::new(
            f64::from(tab.bounds.x + tab.bounds.width * 0.5),
            f64::from(tab.bounds.y + tab.bounds.height * 0.5),
        )?)
    }

    fn dock_center(rect: LogicalRect) -> Result<LogicalPoint> {
        Ok(LogicalPoint::new(
            rect.x() + rect.width() / 2.0,
            rect.y() + rect.height() / 2.0,
        )?)
    }

    #[test]
    fn workbench_pseudo_localization() -> Result<()> {
        with_workbench_stack(check_localized_workbench)
    }

    #[test]
    fn workbench_outliner_accessibility() -> Result<()> {
        with_workbench_stack(check_outliner_accessibility)
    }

    #[test]
    fn select_presence_replays_removal_into_live_accesskit_tree() -> Result<()> {
        use accesskit::TreeId;
        use accesskit_consumer::{NodeRef, Tree, TreeChangeHandler};
        use fret_a11y::{Accessibility, GraftTarget};
        use fret_base::BaseRuntime;
        use fret_core::{
            SeatId, UiTree,
            layout::{LayoutPass, ViewportMetrics},
        };
        use fret_data::{DataStore, parse_blueprint};

        struct IgnoreChanges;
        impl TreeChangeHandler for IgnoreChanges {
            fn node_added(&mut self, _: &NodeRef<'_>) {}
            fn node_updated(&mut self, _: &NodeRef<'_>, _: &NodeRef<'_>) {}
            fn focus_moved(&mut self, _: Option<&NodeRef<'_>>, _: Option<&NodeRef<'_>>) {}
            fn node_removed(&mut self, _: &NodeRef<'_>) {}
        }

        let mut tree = UiTree::new();
        let mut store = DataStore::new();
        let mut controls = BaseRuntime::default();
        let mut text = TextLayoutCache::new();
        let mount = controls.mount(
            &mut tree,
            &mut store,
            parse_blueprint(
                r#"
                @fret(1)

                export component Picker() {
                    col(w: 320dp, h: 240dp) {
                        select(key: "picker", w: 180dp) {
                            row(key: "opener", w: 100dp, h: 30dp, a11y_label: "Pick") as part trigger
                            col(key: "popup", w: 100dp) as part content {
                                text("One", key: "one", item_key: "one", h: 24dp, selectable: false)
                                    as part option
                                text("Two", key: "two", item_key: "two", h: 24dp, selectable: false)
                                    as part option
                            }
                        }
                    }
                }
            "#,
            )?,
            "Picker",
            Default::default(),
        )?;
        let root = mount.root();
        let [picker, opener, popup, one, two] =
            ["picker", "opener", "popup", "one", "two"].map(|key| {
                mount
                    .live_nodes()
                    .find(|&node| tree.key(node) == Some(key))
                    .unwrap()
            });
        let mut bridge = Accessibility::default();
        bridge.set_active(true);
        let mut publish = |bridge: &mut Accessibility, tree: &mut UiTree| {
            tree.layout(
                LayoutPass::new(ViewportMetrics::new([320.0, 240.0])).with_text(&mut text, 1.0),
            );
            bridge.update(
                tree,
                root,
                &mut text,
                GraftTarget {
                    tree_id: TreeId::ROOT,
                    scale: 1.0,
                },
            )
        };
        let mut consumer = Tree::new(publish(&mut bridge, &mut tree).pop().unwrap(), true);
        assert!(tree.set_focus_in(root, opener));
        let id = controls.control(picker).unwrap();
        assert!(controls.open_collection(&mut tree, root, id, SeatId::PRIMARY));
        tree.set_exit_transition(popup, true);
        for update in publish(&mut bridge, &mut tree) {
            consumer.update_and_process_changes(update, &mut IgnoreChanges);
        }
        let [opener_id, popup_id, first_id, second_id] =
            [opener, popup, one, two].map(|node| bridge.published_id(node).unwrap());
        let node = |consumer: &Tree, id| {
            consumer
                .state()
                .node_by_tree_local_id(id, TreeId::ROOT)
                .is_some()
        };
        let active = |consumer: &Tree| {
            consumer
                .state()
                .node_by_tree_local_id(opener_id, TreeId::ROOT)
                .unwrap()
                .data()
                .active_descendant()
        };
        assert_eq!(active(&consumer), Some(first_id));
        assert!(
            [popup_id, first_id, second_id]
                .into_iter()
                .all(|id| node(&consumer, id))
        );

        let _ = controls.dispatch(
            &mut tree,
            &mut store,
            root,
            InputEvent::KeyDown {
                stroke: KeyStroke::logical(KeyCode::Escape, Modifiers::default()),
                repeat: false,
            },
            Default::default(),
        );
        let attempt = tree.drain_dismiss_attempts().next().unwrap();
        assert!(controls.resolve_collection_dismissal(&mut tree, &store, attempt, true));
        for exit_complete in [false, true] {
            if exit_complete {
                tree.finish_exit_transition(popup);
                let _ = tree.tick_animations(0.0);
            }
            for update in publish(&mut bridge, &mut tree) {
                consumer.update_and_process_changes(update, &mut IgnoreChanges);
            }
            assert_eq!(tree.layer_surface(popup).is_none(), exit_complete);
            assert!([popup_id, first_id, second_id].into_iter().all(
                |id| !node(&consumer, id) && bridge.published_node(TreeId::ROOT, id).is_none()
            ));
            assert_eq!(active(&consumer), None);
        }
        Ok(())
    }

    fn check_outliner_accessibility() -> Result<()> {
        use fret_a11y::{Accessibility, GraftTarget};

        let (mut editor, mut scene, _, _) = HeadlessEditor::new()?;
        let mut bridge = Accessibility::default();
        bridge.set_active(true);
        let update = bridge
            .update(
                &scene.tree,
                scene.root,
                &mut editor.text,
                GraftTarget {
                    tree_id: accesskit::TreeId::ROOT,
                    scale: 1.0,
                },
            )
            .pop()
            .ok_or("Missing AccessKit tree")?;
        let consumer = accesskit_consumer::Tree::new(update, true);
        let outline = editor.app.workspace.hierarchy.outline;
        let id = bridge
            .published_id(outline)
            .ok_or("Outliner absent in AccessKit")?;
        let node = consumer
            .state()
            .node_by_tree_local_id(id, accesskit::TreeId::ROOT)
            .ok_or("Outliner absent in AccessKit")?;
        assert_eq!(node.role(), accesskit::Role::Tree);
        let row = editor
            .app
            .workspace
            .hierarchy
            .row(0)
            .ok_or("Outliner row is missing")?;
        assert!(
            scene.accessibility_action(
                SCENE,
                editor.app.as_mut(),
                &bridge,
                accesskit::ActionRequest {
                    action: accesskit::Action::Click,
                    target_tree: accesskit::TreeId::ROOT,
                    target_node: bridge
                        .published_id(row)
                        .ok_or("Outliner row absent in AccessKit")?,
                    data: None,
                }
            )
        );
        Ok(())
    }

    fn check_localized_workbench() -> Result<()> {
        let (mut editor, mut scene, _, _) = HeadlessEditor::new()?;
        let outline = editor.app.workspace.hierarchy.outline;
        let row = editor
            .app
            .workspace
            .hierarchy
            .row(0)
            .ok_or("Outliner row is missing")?;
        click(&mut editor, SCENE, &mut scene, row)?;
        scene
            .store
            .set_localizer(Some(Box::new(PseudoLocalizer::new(
                EnglishWorkbench,
                Direction::Rtl,
            ))));
        let status = PseudoLocalizer::transform("Scene is ready", Direction::Rtl);
        super::super::set_label(&mut scene.store, "editor.status", &status);
        let rename = PseudoLocalizer::transform("Sector component", Direction::Rtl);
        assert!(
            editor
                .app
                .workspace
                .hierarchy
                .rename(&mut scene, &RowKey::Uint(0), &rename)?
        );
        editor.frame(SCENE, &mut scene, SIZE, Duration::from_millis(200))?;
        assert_eq!(scene.tree.root_direction(), Direction::Rtl);
        assert!(scene.tree.node_ids().any(|node| {
            scene.tree.eligibility(node).is_painted()
                && scene.tree.text_content(node).is_some_and(|text| text.as_str() == status)
        }));
        assert!(scene.tree.node_ids().any(|node| {
            scene.tree.text_content(node).is_some_and(|text| text.as_str() == rename)
                && std::iter::successors(Some(node), |&node| scene.tree.parent(node))
                    .any(|node| node == row)
        }));
        let label = labelled(&scene, "Command palette")?;
        let root = scene.tree.bounds(scene.root).unwrap();
        for node in [label, outline, row] {
            let rect = scene.tree.visual_bounds(node).unwrap();
            assert!(rect.width > 0.0 && rect.height > 0.0);
            assert!(root.contains(rect.x, rect.y));
            assert!(root.contains(rect.x + rect.width, rect.y + rect.height));
        }
        check_layout_anomalies(&scene, &mut editor.text);
        Ok(())
    }

    fn check_layout_anomalies(scene: &HostedSurface, text: &mut TextLayoutCache) {
        use fret_tooling::oracle::{
            LayoutInput, LayoutIssueKind, LayoutPolicy, OracleVerdict, inspect_layout,
        };

        let anomalies: Vec<_> = inspect_layout(LayoutInput {
            tree: &scene.tree,
            root: scene.root,
            source: None,
            text,
            root_font_size: frame_input(scene.root, SIZE).viewport.root_font_size,
            scale_factor: 1.0,
            text_scale: 1.0,
            policy: LayoutPolicy::AllBoxes,
        })
        .issues
        .into_iter()
        .filter(|issue| {
            issue.finding.verdict == OracleVerdict::Fail
                && matches!(
                    issue.kind,
                    LayoutIssueKind::ZeroWidth
                        | LayoutIssueKind::ZeroHeight
                        | LayoutIssueKind::ChildOverflow { .. }
                        | LayoutIssueKind::TextTruncation
                )
        })
        .collect();
        assert!(anomalies.is_empty(), "{:#?}", anomalies.into_iter().map(|issue| {
            let node = issue.node;
            let ancestry: Vec<_> = std::iter::successors(Some(node), |&node| scene.tree.parent(node))
                .take(5).filter_map(|node| scene.tree.key(node)).collect();
            let style = scene.tree.style(node).unwrap();
            (node, ancestry, scene.tree.kind(node), scene.tree.text_content(node).map(|text| text.as_str().to_owned()), (style.width, style.height, style.display), issue.kind, issue.finding.measurements)
        }).collect::<Vec<_>>());
    }

    #[test]
    fn workbench_reflows_vec4_in_a_280_pixel_inspector() -> Result<()> {
        with_workbench_stack(|| {
            let (mut editor, mut scene, _, _) = HeadlessEditor::new()?;
            let mut narrow = false;
            editor.interactive_snapshots(&mut scene, |_, scene, size, name| {
                if name == "editor-inspector-narrow-280" {
                    assert_eq!(size, NARROW_SIZE);
                    check_narrow_inspector(scene)?;
                    check_workbench_chrome(scene)?;
                    narrow = true;
                }
                Ok(())
            })?;
            assert!(narrow);
            Ok(())
        })
    }

    fn check_workbench_chrome(scene: &HostedSurface) -> Result<()> {
        let tree = &scene.tree;
        let caption = |label: &str| {
            let mut nodes = vec![scene.root];
            while let Some(node) = nodes.pop() {
                if tree.eligibility(node).is_painted()
                    && tree
                        .text_content(node)
                        .is_some_and(|text| text.as_str() == label)
                {
                    return Ok(node);
                }
                nodes.extend(tree.children(node));
            }
            Err(format!("Missing workbench caption {label}"))
        };
        let mut previous_right = 0.0;
        for label in [
            "File",
            "Edit",
            "View",
            "Help",
            "Undo",
            "Inspect UI",
            "Assets",
            "Stage",
        ] {
            let node = caption(label)?;
            let color = tree.node_foreground(node);
            assert!(
                color.r > 0.1 && color.g > 0.1 && color.b > 0.1,
                "{label}: {color:?}"
            );
            if matches!(label, "File" | "Edit" | "View" | "Help") {
                let bounds = tree.bounds(node).ok_or("Missing menu caption bounds")?;
                assert!(
                    bounds.x >= previous_right + 2.0,
                    "Menu spacing before {label}"
                );
                previous_right = bounds.x + bounds.width;
            }
        }
        Ok(())
    }

    fn check_narrow_inspector(scene: &HostedSurface) -> Result<()> {
        let inspector = find(scene, "inspector_fields")?;
        assert_eq!(
            scene
                .tree
                .bounds(inspector)
                .ok_or("Inspector bounds")?
                .width,
            280.0
        );
        let axes = field(scene, "Rotation", "axes")?;
        let mut geometry = Vec::new();
        for axis in ["X", "Y", "Z", "W"] {
            let node = labelled(scene, &format!("Rotation {axis}"))?;
            assert!(
                std::iter::successors(scene.tree.parent(node), |&parent| scene.tree.parent(parent))
                    .any(|ancestor| ancestor == axes)
            );
            geometry.push(scene.tree.bounds(node).ok_or("Vector input bounds")?);
        }
        let [x, y, z, w]: [_; 4] = geometry.try_into().expect("four vector channels");
        assert!([x, y, z, w].iter().all(|rect| rect.width >= 40.0));
        assert_eq!((x.x, y.x), (z.x, w.x));
        assert_eq!(x.y, y.y);
        assert_eq!(z.y, w.y);
        assert!(y.x > x.x && z.y > x.y);
        Ok(())
    }

    struct EnglishWorkbench;

    impl Localizer for EnglishWorkbench {
        fn revision(&self) -> u64 {
            1
        }

        fn locale(&self) -> &str {
            "en"
        }

        fn direction(&self) -> Direction {
            Direction::Ltr
        }

        fn format(&self, request: &L10nRequest<'_>, output: &mut String) -> bool {
            let source = match request.key {
                "editor-commands" => "Commands",
                "editor-command-palette" => "Command palette",
                "editor-scene-viewport" => "Scene viewport",
                "editor-assets" => "Assets",
                "editor-asset-zoom-out" => "Smaller asset tiles",
                "editor-asset-zoom-in" => "Larger asset tiles",
                _ => return false,
            };
            output.push_str(source);
            true
        }
    }
}
