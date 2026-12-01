use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

use fret_core::input::Modifiers;
use fret_core::layout::ViewportMetrics;
use fret_core::observe::SnapshotMode;
use fret_core::semantics::SemanticsFlags;
use fret_core::{
    InputEvent, InputResponse, NodeId, PointerButton, PointerId, PseudoState, UiValue,
};
use fret_data::frame::SurfaceFrameInput;
use fret_host::dock::SurfaceId;
#[cfg(feature = "vello")]
use fret_host::session::VectorFrame;
use fret_host::session::{HostApp, HostedSurface, NativeKey};
use fret_render::{Rect, UiSurface};
#[cfg(feature = "vello")]
use fret_wgpu::vello_layer::VelloLayerRenderer;
use fret_wgpu::{FrameStats, PassTargetKey, UiPassState, WgpuUiRenderer};
use winit::{
    event::ElementState,
    keyboard::{Key, NamedKey},
};

use super::lists::LOG_COUNT;
use super::scene::{COLOR_FORMAT, texture};
use super::{CONSOLE, Editor, Result, SCENE, SCENE_TEXTURES, SIZE, find, model};

const TARGET: PassTargetKey = PassTargetKey::new(COLOR_FORMAT);
const SURFACE: UiSurface = UiSurface::Offscreen {
    width: SIZE[0] as f32,
    height: SIZE[1] as f32,
    scale_factor: 1.0,
};
const TIMEOUT: Duration = Duration::from_secs(10);

struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    renderer: WgpuUiRenderer,
    pass: UiPassState,
    output: wgpu::Texture,
    view: wgpu::TextureView,
    #[cfg(feature = "vello")]
    vectors: VelloLayerRenderer,
}

impl Gpu {
    fn new(adapter: &wgpu::Adapter) -> Result<Self> {
        let (device, queue) = pollster::block_on(adapter.request_device(&Default::default()))?;
        let renderer = WgpuUiRenderer::new(&device, adapter)?;
        let mut pass = renderer.create_pass_state();
        pass.set_glyph_display_transfer(fret_render::ColorTransfer::Srgb);
        let output = texture(
            &device,
            "Editor smoke output",
            SIZE,
            COLOR_FORMAT,
            wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        );
        let view = output.create_view(&Default::default());
        Ok(Self {
            #[cfg(feature = "vello")]
            vectors: VelloLayerRenderer::new(&device, &queue),
            device,
            queue,
            renderer,
            pass,
            output,
            view,
        })
    }

    fn frame(
        &mut self,
        editor: &mut Editor,
        id: SurfaceId,
        ui: &mut HostedSurface,
    ) -> Result<(FrameStats, wgpu::SubmissionIndex)> {
        let mut encoder = self.device.create_command_encoder(&Default::default());
        if id == SCENE {
            editor.workspace.prepare(ui, SURFACE);
            editor.workspace.draw_scene(
                &self.device,
                &self.queue,
                &mut self.renderer,
                &mut encoder,
            );
        } else {
            editor.prepare_console(ui);
        }
        #[cfg(feature = "vello")]
        let mut prepass = self.vectors.begin_prepass();
        #[cfg(feature = "vello")]
        editor.vector_frame(
            id,
            ui,
            VectorFrame::new(&mut prepass, &mut encoder, SURFACE),
        )?;
        #[cfg(feature = "vello")]
        let mut registry = self.renderer.texture_transaction();
        #[cfg(feature = "vello")]
        let prepass = prepass
            .stage_registry(|layer, desc| registry.stage(fret_render::TextureId(layer.0), desc))?;
        #[cfg(feature = "vello")]
        let renderer = &mut *registry;
        #[cfg(not(feature = "vello"))]
        let renderer = &mut self.renderer;
        ui.step(
            SurfaceFrameInput::new(
                ui.root,
                ViewportMetrics::new(SURFACE.logical_size().into()),
                1.0,
                0.0,
            )
            .for_surface(SURFACE),
            editor.frame_mounts(id),
        )?;
        let stats = renderer.prepare_with_resolver(
            &mut self.pass,
            &self.queue,
            ui.draw_list(),
            TARGET,
            SURFACE,
            &ui.text,
        )?;
        ui.frame_stats = stats;
        renderer.prepare_layers(
            &mut self.pass,
            &mut encoder,
            SIZE,
            fret_wgpu::BackdropSource::Clear(wgpu::Color::BLACK),
        )?;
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
                &mut fret_wgpu::UiRenderPass::new(&mut pass, SIZE),
            )?;
        }
        let submission = self.queue.submit([encoder.finish()]);
        #[cfg(feature = "vello")]
        {
            prepass.submitted(&submission);
            registry.submitted(&submission);
        }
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
        let stride = (SIZE[0] * 4).div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
            * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
        let buffer = self.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Editor smoke readback"),
            size: u64::from(stride) * u64::from(SIZE[1]),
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
            self.output.size(),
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
            .flat_map(|row| row[..SIZE[0] as usize * 4].iter().copied())
            .collect();
        Ok(pixels)
    }
}

fn dispatch(
    editor: &mut Editor,
    id: SurfaceId,
    ui: &mut HostedSurface,
    event: InputEvent,
) -> InputResponse {
    if editor.intercept_input(id, ui, &event) {
        return InputResponse {
            consumed: true,
            ..Default::default()
        };
    }
    let mut response =
        ui.widgets
            .dispatch(&mut ui.tree, ui.root, event.clone(), Default::default());
    let commands = editor.on_actions(id, ui, Some(&event), &mut response, &mut Default::default());
    assert!(commands.is_empty(), "unexpected host command {commands:?}");
    assert!(ui.store.drain_actions(&mut ui.tree).is_empty());
    response
}

fn native_key(
    editor: &mut Editor,
    ui: &mut HostedSurface,
    key: Key,
    text: Option<&str>,
    modifiers: Modifiers,
) {
    for state in [ElementState::Pressed, ElementState::Released] {
        NativeKey {
            key_without_modifiers: None,
            physical_key: None,
            right_alt: false,
            key: &key,
            state,
            repeat: false,
            text,
            modifiers,
            is_synthetic: false,
        }
        .dispatch(|event| dispatch(editor, SCENE, ui, event));
    }
}

fn center(ui: &HostedSurface, node: NodeId) -> [f32; 2] {
    let bounds = ui.tree.visual_bounds(node).expect("laid-out test node");
    assert!(
        bounds.width > 0.0 && bounds.height > 0.0,
        "empty test node {node:?}"
    );
    [
        bounds.x + bounds.width * 0.5,
        bounds.y + bounds.height * 0.5,
    ]
}

fn press(
    editor: &mut Editor,
    id: SurfaceId,
    ui: &mut HostedSurface,
    [x, y]: [f32; 2],
) -> InputResponse {
    dispatch(
        editor,
        id,
        ui,
        InputEvent::PointerDown {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point: [x, y],
        },
    )
}

fn release(editor: &mut Editor, id: SurfaceId, ui: &mut HostedSurface, [x, y]: [f32; 2]) {
    dispatch(
        editor,
        id,
        ui,
        InputEvent::PointerUp {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point: [x, y],
        },
    );
}

fn click(editor: &mut Editor, id: SurfaceId, ui: &mut HostedSurface, node: NodeId) {
    let point = center(ui, node);
    assert!(press(editor, id, ui, point).consumed);
    release(editor, id, ui, point);
}

fn motion(
    editor: &mut Editor,
    ui: &mut HostedSurface,
    [x, y]: [f32; 2],
    delta: [f32; 2],
) -> InputResponse {
    dispatch(
        editor,
        SCENE,
        ui,
        InputEvent::PointerMove {
            id: PointerId::Mouse,
            delta,
            point: [x, y],
        },
    )
}

fn wheel(editor: &mut Editor, id: SurfaceId, ui: &mut HostedSurface, [x, y]: [f32; 2], dy: f32) {
    assert!(
        dispatch(
            editor,
            id,
            ui,
            InputEvent::Wheel {
                id: PointerId::Mouse,
                delta: [0.0, dy],
                modifiers: Default::default(),
                point: [x, y]
            }
        )
        .consumed
    );
}

fn region(pixels: &[u8], rect: Rect) -> impl Iterator<Item = &[u8; 4]> {
    let x0 = (rect.x.ceil() as usize).min(SIZE[0] as usize);
    let x1 = ((rect.x + rect.width).floor() as usize).min(SIZE[0] as usize);
    let y0 = (rect.y.ceil() as usize).min(SIZE[1] as usize);
    let y1 = ((rect.y + rect.height).floor() as usize).min(SIZE[1] as usize);
    (y0..y1).flat_map(move |y| {
        let row = y * SIZE[0] as usize;
        pixels[(row + x0) * 4..(row + x1) * 4]
            .as_chunks::<4>()
            .0
            .iter()
    })
}

fn changed_pixels(before: &[u8], after: &[u8], rect: Rect) -> usize {
    region(before, rect)
        .zip(region(after, rect))
        .filter(|(a, b)| a != b)
        .count()
}

fn viewport(editor: &mut Editor, ui: &mut HostedSurface, gpu: &mut Gpu) -> Result<()> {
    let node = editor.workspace.viewport;
    let (stats, _) = gpu.frame(editor, SCENE, ui)?;
    assert_eq!(stats.external_textures, SCENE_TEXTURES);
    assert_eq!(
        gpu.renderer.external_texture_count(),
        SCENE_TEXTURES as usize
    );
    assert!(stats.glyph_instances > 50);
    let before = gpu.pixels()?;
    #[cfg(feature = "vello")]
    {
        let curves = curve_bounds(ui)?;
        let count = |color: [u8; 3]| {
            region(&before, curves)
                .filter(|pixel| pixel.iter().zip(color).all(|(&a, b)| a.abs_diff(b) <= 3))
                .count()
        };
        assert!(count([76, 157, 174]) > 100, "Vello grid pixels");
        assert!(count([253, 155, 107]) > 100, "Vello trace pixels");
        assert_eq!(
            ui.tree.hit_test(
                ui.root,
                [
                    curves.x + curves.width * 0.5,
                    curves.y + curves.height * 0.5
                ]
            ),
            Some(node),
            "the curve overlay passes pointer input to the viewport"
        );
    }
    let outer = ui.tree.bounds(node).expect("viewport bounds");
    let fit = ui.tree.viewport_content_rect(node).unwrap();
    let [x, y] = center(ui, node);
    assert!(
        region(&before, fit)
            .filter(|p| p[1].saturating_sub(p[0]) > 32 && p[1].saturating_sub(p[2]) > 14)
            .count()
            > 100,
        "the selected 3D object is visible in the leased texture"
    );

    let yaw = editor.workspace.camera.yaw;
    let margin = if fit.y > outer.y + 2.0 {
        [x, (fit.y + outer.y) * 0.5]
    } else {
        [(fit.x + outer.x) * 0.5, y]
    };
    assert!(outer.contains(margin[0], margin[1]) && !fit.contains(margin[0], margin[1]));
    assert_eq!(press(editor, SCENE, ui, margin).viewport_hit, None);
    motion(editor, ui, [margin[0] + 30.0, margin[1]], [30.0, 0.0]);
    release(editor, SCENE, ui, [margin[0] + 30.0, margin[1]]);
    assert_eq!(editor.workspace.camera.yaw, yaw);

    let response = press(editor, SCENE, ui, [x, y]);
    let (target, local) = response.viewport_hit.expect("scene input handoff");
    assert_eq!(target, node);
    assert!((local[0] - fit.width * 0.5).abs() < 1.0 && (local[1] - fit.height * 0.5).abs() < 1.0);
    motion(editor, ui, [x + 85.0, y + 28.0], [85.0, 28.0]);
    release(editor, SCENE, ui, [x + 85.0, y + 28.0]);
    assert_ne!(editor.workspace.camera.yaw, yaw);
    gpu.frame(editor, SCENE, ui)?;
    assert!(
        changed_pixels(&before, &gpu.pixels()?, fit) > 1_000,
        "camera orbit changed scene pixels"
    );
    Ok(())
}

#[cfg(feature = "vello")]
fn curve_bounds(ui: &HostedSurface) -> Result<Rect> {
    ui.tree
        .visual_bounds(find(ui, "curve_grid")?)
        .ok_or_else(|| "missing curve overlay bounds".into())
}

fn hierarchy_and_undo(editor: &mut Editor, ui: &mut HostedSurface, gpu: &mut Gpu) -> Result<()> {
    let hierarchy = &editor.workspace.hierarchy;
    assert_eq!(editor.workspace.objects.len(), 10_000);
    assert!((1..=6).contains(&hierarchy.rows.pool.len()));
    let origin: Vec<_> = hierarchy
        .rows
        .window
        .clone()
        .filter_map(|id| hierarchy.rows.pool.get(&id))
        .collect();
    let panel = center(ui, hierarchy.rows.panel);
    let first = hierarchy.row(ui, 0).expect("first sector");
    let fold = ui.tree.children(first)[0];
    click(editor, SCENE, ui, fold);
    gpu.frame(editor, SCENE, ui)?;
    assert!(!editor.workspace.hierarchy.open[0]);

    wheel(editor, SCENE, ui, panel, 1_000_000.0);
    gpu.frame(editor, SCENE, ui)?;
    let hierarchy = &editor.workspace.hierarchy;
    assert!((1..=6).contains(&hierarchy.rows.pool.len()));
    assert!(
        hierarchy
            .rows
            .window
            .clone()
            .filter_map(|id| hierarchy.rows.pool.get(&id))
            .any(|node| origin.contains(&node)),
        "sector slots recycled"
    );
    let last_id = editor.workspace.objects.len() - 1;
    let last = hierarchy.row(ui, last_id).expect("last scene object");
    click(editor, SCENE, ui, last);
    assert_eq!(editor.workspace.selected, last_id);
    assert!(ui.tree.pseudo_state(last).contains(PseudoState::SELECTED));
    wheel(editor, SCENE, ui, panel, -1_000_000.0);
    gpu.frame(editor, SCENE, ui)?;
    assert!(!editor.workspace.hierarchy.open[0]);
    assert_eq!(editor.workspace.selected, last_id);

    let before = gpu.pixels()?;
    let fit = ui
        .tree
        .viewport_content_rect(editor.workspace.viewport)
        .unwrap();
    let field = ui
        .store
        .find_path(model::SIZE)
        .expect("reflected size path");
    let size_node = editor.workspace.inspector.editor_nodes(field)[0];
    let [x, y] = center(ui, size_node);
    let value = editor.workspace.objects[last_id].size;
    assert_eq!(press(editor, SCENE, ui, [x, y]).target, Some(size_node));
    assert_eq!(
        motion(editor, ui, [x + 18.0, y], [18.0, 0.0]).pointer_lock,
        Some(true)
    );
    motion(editor, ui, [x + 48.0, y], [30.0, 0.0]);
    assert!(
        editor.workspace.undo.is_empty(),
        "live edits never create an Undo step"
    );
    assert_ne!(editor.workspace.objects[last_id].size, value);
    release(editor, SCENE, ui, [x + 48.0, y]);
    assert_eq!(editor.workspace.undo.len(), 1);
    gpu.frame(editor, SCENE, ui)?;
    assert!(
        changed_pixels(&before, &gpu.pixels()?, fit) > 100,
        "reflected size changed the rendered mesh"
    );

    let undo = Modifiers::PRIMARY;
    native_key(editor, ui, Key::Character("z".into()), Some("z"), undo);
    assert!(editor.workspace.undo.is_empty());
    assert_eq!(editor.workspace.objects[last_id].size, value);
    assert_eq!(ui.store.get(field), Some(&UiValue::F64(value)));
    gpu.frame(editor, SCENE, ui)?;
    assert_eq!(
        changed_pixels(&before, &gpu.pixels()?, fit),
        0,
        "Undo restored the previous scene pixels"
    );

    click(editor, SCENE, ui, size_node);
    assert!(ui.tree.is_text_editing(size_node));
    for key in ["1", ".", "7", "5"] {
        native_key(
            editor,
            ui,
            Key::Character(key.into()),
            Some(key),
            Modifiers::default(),
        );
        assert!(editor.workspace.undo.is_empty(), "typing is a live edit");
    }
    assert_eq!(ui.tree.text_edit(size_node).unwrap().draft(), "1.75");
    assert_eq!(editor.workspace.objects[last_id].size, 1.75);
    native_key(
        editor,
        ui,
        Key::Named(NamedKey::Enter),
        Some("\r"),
        Modifiers::default(),
    );
    assert!(!ui.tree.is_text_editing(size_node));
    assert_eq!(editor.workspace.undo.len(), 1);
    assert_eq!(ui.store.get(field), Some(&UiValue::F64(1.75)));
    gpu.frame(editor, SCENE, ui)?;
    let typed = gpu.pixels()?;
    assert!(changed_pixels(&before, &typed, fit) > 100);
    #[cfg(feature = "vello")]
    assert!(changed_pixels(&before, &typed, curve_bounds(ui)?) > 100);

    native_key(editor, ui, Key::Character("z".into()), Some("z"), undo);
    assert!(editor.workspace.undo.is_empty());
    assert_eq!(editor.workspace.objects[last_id].size, value);
    assert_eq!(ui.store.get(field), Some(&UiValue::F64(value)));
    gpu.frame(editor, SCENE, ui)?;
    let restored = gpu.pixels()?;
    assert_eq!(
        changed_pixels(&before, &restored, fit),
        0,
        "Undo restored the scene after typing"
    );
    #[cfg(feature = "vello")]
    assert_eq!(changed_pixels(&before, &restored, curve_bounds(ui)?), 0);
    Ok(())
}

fn console(editor: &mut Editor, ui: &mut HostedSurface, gpu: &mut Gpu) -> Result<()> {
    let (stats, _) = gpu.frame(editor, CONSOLE, ui)?;
    assert_eq!(stats.external_textures, 0);
    assert!(stats.glyph_instances > 200);
    assert!((1..=45).contains(&editor.console.rows.pool.len()));
    assert_eq!(editor.console.rows.offset, editor.console.rows.limit());
    assert!(editor.console.rows.pool.get(&(LOG_COUNT - 1)).is_some());

    let append = find(ui, "append")?;
    let mode = find(ui, "row_mode")?;
    let latest = find(ui, "latest")?;
    click(editor, CONSOLE, ui, append);
    gpu.frame(editor, CONSOLE, ui)?;
    assert_eq!(editor.console.count, LOG_COUNT + 1);
    assert_eq!(editor.console.rows.offset, editor.console.rows.limit());
    assert!(editor.console.rows.pool.get(&LOG_COUNT).is_some());

    let panel = center(ui, editor.console.rows.panel);
    wheel(editor, CONSOLE, ui, panel, -620.0);
    gpu.frame(editor, CONSOLE, ui)?;
    let reading = editor.console.rows.offset;
    let first = editor.console.rows.axis.lookup(reading);
    click(editor, CONSOLE, ui, append);
    gpu.frame(editor, CONSOLE, ui)?;
    assert_eq!(editor.console.count, LOG_COUNT + 2);
    assert_eq!(editor.console.rows.offset, reading);

    click(editor, CONSOLE, ui, mode);
    gpu.frame(editor, CONSOLE, ui)?;
    assert!(!editor.console.variable);
    assert_eq!(
        editor.console.rows.axis.lookup(editor.console.rows.offset),
        first
    );
    click(editor, CONSOLE, ui, latest);
    click(editor, CONSOLE, ui, append);
    gpu.frame(editor, CONSOLE, ui)?;
    assert_eq!(editor.console.count, LOG_COUNT + 3);
    assert_eq!(editor.console.rows.offset, editor.console.rows.limit());
    assert!(editor.console.rows.pool.get(&(LOG_COUNT + 2)).is_some());
    click(editor, CONSOLE, ui, mode);
    gpu.frame(editor, CONSOLE, ui)?;
    assert!(editor.console.variable);
    assert_eq!(editor.console.rows.offset, editor.console.rows.limit());
    Ok(())
}

fn visual_inspector(editor: &mut Editor, ui: &mut HostedSurface, gpu: &mut Gpu) -> Result<()> {
    let toggle = find(ui, "visual_inspector")?;
    click(editor, SCENE, ui, toggle);
    gpu.frame(editor, SCENE, ui)?;
    gpu.frame(editor, SCENE, ui)?;
    let find_control = |ui: &HostedSurface, label| {
        ui.tree
            .snapshot(SnapshotMode::Inspector)
            .nodes
            .into_iter()
            .find(|node| {
                node.semantics.flags.contains(SemanticsFlags::DEBUG_OVERLAY)
                    && node.semantics.label.as_deref() == Some(label)
            })
            .expect("visual inspector control")
            .id
    };
    let namespace = editor
        .workspace
        .visual
        .as_ref()
        .unwrap()
        .namespace()
        .clone();
    let read = |ui: &HostedSurface, path| {
        ui.store
            .find_path(&namespace.qualify(path))
            .and_then(|id| ui.store.get(id))
            .cloned()
            .expect("visual inspector state")
    };
    assert!(read(ui, "stats").as_str().unwrap().contains("Batch breaks"));
    let pick = find_control(ui, "Pick");
    click(editor, SCENE, ui, pick);
    let viewport = editor.workspace.viewport;
    let point = center(ui, viewport);
    assert!(press(editor, SCENE, ui, point).consumed);
    release(editor, SCENE, ui, point);
    assert_eq!(
        editor.workspace.visual.as_ref().unwrap().selected(),
        Some(viewport)
    );
    gpu.frame(editor, SCENE, ui)?;
    let action = find_control(ui, "Apply");
    click(editor, SCENE, ui, action);
    assert_eq!(read(ui, "report").as_str(), Some("Applied background"));
    assert_eq!(
        ui.tree.style(viewport).unwrap().background,
        fret_render::Color::from_srgb8(57, 90, 145, 255)
    );
    assert!(ui.tree.parent(editor.workspace.inspector.root).is_some());
    let close = find_control(ui, "Close");
    assert!(ui.text.semantic_lines(&ui.tree, close).next().is_some());
    click(editor, SCENE, ui, close);
    assert!(editor.workspace.visual.is_none());
    assert!(ui.text.semantic_lines(&ui.tree, close).next().is_none());
    gpu.frame(editor, SCENE, ui)?;
    Ok(())
}

fn benchmark(
    editor: &mut Editor,
    id: SurfaceId,
    ui: &mut HostedSurface,
    gpu: &mut Gpu,
) -> Result<()> {
    const WARMUP: usize = 16;
    const SAMPLES: usize = 120;
    let (name, panel) = if id == SCENE {
        ("scene + hierarchy", editor.workspace.hierarchy.rows.panel)
    } else {
        ("variable console", editor.console.rows.panel)
    };
    let point = center(ui, panel);
    let mut cpu = Vec::with_capacity(SAMPLES);
    let mut total = Vec::with_capacity(SAMPLES);
    let mut draws = 0;
    for step in 0..WARMUP + SAMPLES {
        let start = Instant::now();
        let direction = if step % 32 < 16 { 1.0 } else { -1.0 };
        if id == SCENE {
            editor.workspace.camera.orbit(1.25, direction * 0.25);
            editor.workspace.scene_dirty = true;
        }
        wheel(
            editor,
            id,
            ui,
            point,
            direction * if id == SCENE { 24.0 } else { -36.0 },
        );
        let (stats, submission) = gpu.frame(editor, id, ui)?;
        let encoded = start.elapsed();
        gpu.wait(submission)?;
        if step >= WARMUP {
            cpu.push(encoded);
            total.push(start.elapsed());
            draws = draws.max(stats.draw_calls);
        }
    }
    cpu.sort_unstable();
    total.sort_unstable();
    let p95 = SAMPLES * 95 / 100 - 1;
    let ms = |time: Duration| time.as_secs_f64() * 1000.0;
    println!(
        "{name}: {SAMPLES} frames, CPU submit p95 {:.2} ms, submit + GPU wait p95 {:.2} ms, max {draws} UI draw calls (120 Hz budget 8.33 ms)",
        ms(cpu[p95]),
        ms(total[p95])
    );
    Ok(())
}

pub(super) fn run(
    mut editor: Editor,
    mut scene: HostedSurface,
    mut logs: HostedSurface,
) -> Result<()> {
    let instance = wgpu::Instance::default();
    let adapter = pollster::block_on(instance.request_adapter(&Default::default()))?;
    let info = adapter.get_info();
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    println!(
        "editor offscreen: {} ({:?}), {profile}, {}×{}",
        info.name, info.backend, SIZE[0], SIZE[1]
    );
    let mut gpu = Gpu::new(&adapter)?;
    viewport(&mut editor, &mut scene, &mut gpu)?;
    hierarchy_and_undo(&mut editor, &mut scene, &mut gpu)?;
    console(&mut editor, &mut logs, &mut gpu)?;
    benchmark(&mut editor, SCENE, &mut scene, &mut gpu)?;
    benchmark(&mut editor, CONSOLE, &mut logs, &mut gpu)?;
    visual_inspector(&mut editor, &mut scene, &mut gpu)?;
    println!(
        "EDITOR_HEADLESS_OK (viewport pixels, virtual hierarchy and console, native key routing, coalesced Undo, Visual Inspector)"
    );
    Ok(())
}
