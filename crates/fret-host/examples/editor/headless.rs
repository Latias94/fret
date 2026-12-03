use std::{
    sync::mpsc,
    time::{Duration, Instant},
};

use fret_core::input::Modifiers;
use fret_core::layout::ViewportMetrics;
use fret_core::observe::SnapshotMode;
use fret_core::semantics::SemanticsFlags;
use fret_core::text::TextLayoutCache;
use fret_core::{
    InputEvent, InputResponse, NodeId, PointerButton, PointerId, PseudoState, Transform2d,
    UiAction, value::VectorChannel,
};
use fret_data::frame::SurfaceFrameInput;
use fret_host::dock::SurfaceId;
#[cfg(feature = "vello")]
use fret_host::session::VectorFrame;
use fret_host::session::{HostApp, HostedSurface, NativeKey};
use fret_render::{Color, Rect, UiSurface};
#[cfg(feature = "vello")]
use fret_wgpu::vello_layer::VelloLayerRenderer;
use fret_wgpu::{FrameStats, PassTargetKey, UiPassState, WgpuUiRenderer};
use fret_widgets::TargetId;
use fret_widgets::asset::AssetId;
use fret_widgets::color::{Hsv, format_hex, parse_hex};
use winit::{
    event::ElementState,
    keyboard::{Key, NamedKey},
};

use super::lists::LOG_COUNT;
use super::scene::{COLOR_FORMAT, texture};
use super::{
    CONSOLE, Editor, PREVIEW, Result, SCENE, SCENE_TEXTURES, SIZE, find, model,
    studio::{OPTICS, PROXY_MESH, STAGE},
};

const TARGET: PassTargetKey = PassTargetKey::new(COLOR_FORMAT);
const SURFACE: UiSurface = UiSurface::Offscreen {
    width: SIZE[0] as f32,
    height: SIZE[1] as f32,
    scale_factor: 1.0,
};
const TIMEOUT: Duration = Duration::from_secs(10);

struct HeadlessEditor {
    app: Editor,
    text: TextLayoutCache,
}

impl HeadlessEditor {
    fn new() -> Result<(Self, HostedSurface, HostedSurface, HostedSurface)> {
        let mut text = super::editor_fonts(false);
        let (app, scene, console, preview) = Editor::new(&mut text)?;
        Ok((Self { app, text }, scene, console, preview))
    }
}

fn frame_input(root: NodeId) -> SurfaceFrameInput {
    SurfaceFrameInput::new(
        root,
        ViewportMetrics::new(SURFACE.logical_size().into()),
        SURFACE.scale_factor(),
        0.0,
    )
    .for_surface(SURFACE)
}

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
        editor: &mut HeadlessEditor,
        id: SurfaceId,
        ui: &mut HostedSurface,
    ) -> Result<(FrameStats, wgpu::SubmissionIndex)> {
        let HeadlessEditor { app, text } = editor;
        let mut encoder = self.device.create_command_encoder(&Default::default());
        let input = frame_input(ui.root);
        let surface = input.render_surface();
        if id == SCENE {
            app.workspace.sync_preview_history(ui)?;
            app.prepare_scene(ui, input, text);
            app.workspace.draw_scene(
                ui,
                &self.device,
                &self.queue,
                &mut self.renderer,
                &mut encoder,
            );
        } else if id == CONSOLE {
            app.prepare_console(ui);
        } else if id == PREVIEW {
            app.preview
                .prepare(ui, &app.workspace.studio.catalog, &app.workspace.document)?;
        }
        #[cfg(feature = "vello")]
        let mut prepass = self.vectors.begin_prepass();
        #[cfg(feature = "vello")]
        app.vector_frame(
            id,
            ui,
            VectorFrame::new(&mut prepass, &mut encoder, surface),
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
        ui.step(input, text, app.frame_mounts(id))?;
        let stats = renderer.prepare_with_resolver(
            &mut self.pass,
            &self.queue,
            ui.draw_list(),
            TARGET,
            surface,
            text,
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

    fn dump_png(&self, path: &std::path::Path) -> Result<()> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let rgba = self.pixels()?;
        let file = std::fs::File::create(path)?;
        let mut encoder = png::Encoder::new(std::io::BufWriter::new(file), SIZE[0], SIZE[1]);
        encoder.set_color(png::ColorType::Rgba);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header()?;
        writer.write_image_data(&rgba)?;
        Ok(())
    }
}

fn dispatch(
    editor: &mut HeadlessEditor,
    id: SurfaceId,
    ui: &mut HostedSurface,
    event: InputEvent,
) -> InputResponse {
    let HeadlessEditor { app, text } = editor;
    if app.intercept_input(id, ui, &event) {
        return InputResponse {
            consumed: true,
            ..Default::default()
        };
    }
    let mut response =
        ui.widgets
            .dispatch(&mut ui.tree, ui.root, event.clone(), Default::default());
    let attempts = ui.tree.drain_dismiss_attempts().collect::<Vec<_>>();
    for attempt in attempts {
        let accept = app.accept_dismiss_attempt(id, ui, attempt);
        let _ = ui.tree.resolve_dismiss_attempt(attempt, accept);
    }
    ui.store
        .resolve_authored_events(&mut ui.tree, |_, _, _| false);
    let commands = app.on_actions(
        id,
        ui,
        Some(&event),
        &mut response,
        &mut Default::default(),
        text,
    );
    assert!(
        commands
            .iter()
            .all(|command| matches!(command, fret_host::session::HostCommand::Redraw(_))),
        "unexpected host command {commands:?}"
    );
    assert!(ui.store.drain_actions(&mut ui.tree).is_empty());
    ui.flush_with_mount_deltas(text, app.frame_mounts(id), |_, _, _, _| {})
        .expect("editor bindings");
    response
}

fn native_key(
    editor: &mut HeadlessEditor,
    ui: &mut HostedSurface,
    key: Key,
    text: Option<&str>,
    modifiers: Modifiers,
) {
    surface_key(editor, SCENE, ui, key, text, modifiers);
}

fn surface_key(
    editor: &mut HeadlessEditor,
    id: SurfaceId,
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
        .dispatch(|event| dispatch(editor, id, ui, event));
    }
    ui.tree.set_input_modifiers(Modifiers::default());
}

fn find_label(ui: &HostedSurface, root: NodeId, label: &str) -> Option<NodeId> {
    if ui
        .tree
        .visual_bounds(root)
        .is_some_and(|bounds| bounds.width > 0.0 && bounds.height > 0.0)
        && ui
            .tree
            .authored_semantics(root)
            .and_then(|semantics| semantics.label.as_deref())
            == Some(label)
    {
        return Some(root);
    }
    ui.tree
        .children(root)
        .iter()
        .find_map(|&child| find_label(ui, child, label))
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
    editor: &mut HeadlessEditor,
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

fn release(editor: &mut HeadlessEditor, id: SurfaceId, ui: &mut HostedSurface, [x, y]: [f32; 2]) {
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

fn click(editor: &mut HeadlessEditor, id: SurfaceId, ui: &mut HostedSurface, node: NodeId) {
    let point = center(ui, node);
    assert!(press(editor, id, ui, point).consumed);
    release(editor, id, ui, point);
}

fn motion(
    editor: &mut HeadlessEditor,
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

fn wheel(
    editor: &mut HeadlessEditor,
    id: SurfaceId,
    ui: &mut HostedSurface,
    [x, y]: [f32; 2],
    dy: f32,
) {
    assert!(dispatch(editor, id, ui, wheel_event([x, y], dy)).consumed);
}

fn wheel_event(point: [f32; 2], dy: f32) -> InputEvent {
    InputEvent::Wheel {
        id: PointerId::Mouse,
        delta: [0.0, dy],
        modifiers: Modifiers::default(),
        point,
    }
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

fn viewport(editor: &mut HeadlessEditor, ui: &mut HostedSurface, gpu: &mut Gpu) -> Result<()> {
    let node = editor.app.workspace.viewport;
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

    let yaw = editor.app.workspace.camera.yaw;
    let margin = if fit.y > outer.y + 2.0 {
        [x, (fit.y + outer.y) * 0.5]
    } else {
        [(fit.x + outer.x) * 0.5, y]
    };
    assert!(outer.contains(margin[0], margin[1]) && !fit.contains(margin[0], margin[1]));
    assert_eq!(press(editor, SCENE, ui, margin).viewport_hit, None);
    motion(editor, ui, [margin[0] + 30.0, margin[1]], [30.0, 0.0]);
    release(editor, SCENE, ui, [margin[0] + 30.0, margin[1]]);
    assert_eq!(editor.app.workspace.camera.yaw, yaw);

    let response = press(editor, SCENE, ui, [x, y]);
    let (target, local) = response.viewport_hit.expect("scene input handoff");
    assert_eq!(target, node);
    assert!((local[0] - fit.width * 0.5).abs() < 1.0 && (local[1] - fit.height * 0.5).abs() < 1.0);
    motion(editor, ui, [x + 85.0, y + 28.0], [85.0, 28.0]);
    release(editor, SCENE, ui, [x + 85.0, y + 28.0]);
    assert_ne!(editor.app.workspace.camera.yaw, yaw);
    gpu.frame(editor, SCENE, ui)?;
    assert!(
        changed_pixels(&before, &gpu.pixels()?, fit) > 1_000,
        "camera orbit changed scene pixels"
    );
    Ok(())
}

#[test]
fn camera_orbit_and_zoom_each_schedule_one_scene_redraw() -> Result<()> {
    use fret_core::input::{PointerPhase, ScrollPhase};
    use fret_host::session::HostCommand;

    let (mut editor, mut ui, _, _) = HeadlessEditor::new()?;
    let [x, y] = center(&ui, editor.app.workspace.viewport);
    let dispatch =
        |editor: &mut HeadlessEditor, ui: &mut HostedSurface, phase: PointerPhase, point| {
            let event = phase.at(PointerId::Mouse, point);
            let mut response =
                ui.widgets
                    .dispatch(&mut ui.tree, ui.root, event.clone(), Default::default());
            editor.app.workspace.actions(
                ui,
                Some(&event),
                &mut response,
                &mut Default::default(),
                &mut editor.text,
            )
        };
    let _ = dispatch(
        &mut editor,
        &mut ui,
        PointerPhase::Down(PointerButton::Primary),
        [x, y],
    )?;
    let yaw = editor.app.workspace.camera.yaw;
    editor.app.workspace.scene_dirty = false;
    let commands = dispatch(
        &mut editor,
        &mut ui,
        PointerPhase::Move([16.0, 4.0]),
        [x + 16.0, y + 4.0],
    )?;
    assert_ne!(editor.app.workspace.camera.yaw, yaw);
    assert_eq!(
        commands
            .iter()
            .filter(|command| matches!(command, HostCommand::Redraw(SCENE)))
            .count(),
        1
    );
    let _ = dispatch(
        &mut editor,
        &mut ui,
        PointerPhase::Up(PointerButton::Primary),
        [x + 16.0, y + 4.0],
    )?;

    for phase in [
        PointerPhase::Wheel([0.0, 40.0], Default::default()),
        PointerPhase::TrackpadScroll([0.0, 24.0], Default::default(), ScrollPhase::Moved),
    ] {
        editor.app.workspace.scene_dirty = false;
        let commands = dispatch(&mut editor, &mut ui, phase, [x, y])?;
        assert_eq!(
            commands
                .iter()
                .filter(|command| matches!(command, HostCommand::Redraw(SCENE)))
                .count(),
            1
        );
    }
    Ok(())
}

#[cfg(feature = "vello")]
fn curve_bounds(ui: &HostedSurface) -> Result<Rect> {
    ui.tree
        .visual_bounds(find(ui, "curve_grid")?)
        .ok_or_else(|| "missing curve overlay bounds".into())
}

fn assert_residency(editor: &HeadlessEditor, ui: &HostedSurface) {
    let hierarchy = &editor.app.workspace.hierarchy;
    let height = ui
        .tree
        .bounds(hierarchy.panel)
        .expect("outliner viewport")
        .height;
    // One partially visible row, two overscan rows on each side, and the primary seat focus pin.
    assert!(
        height <= SIZE[1] as f32,
        "outliner viewport escaped the window: {height} px"
    );
    let row_limit = (height / 24.0).ceil() as usize + 6;
    let resident = hierarchy.resident(ui).len();
    assert!(
        resident > 0 && resident <= row_limit,
        "{resident} resident rows, limit {row_limit}"
    );
    assert!(
        ui.tree.len() <= hierarchy.node_budget(ui),
        "{} resident UiTree nodes, limit {}",
        ui.tree.len(),
        hierarchy.node_budget(ui)
    );
}

fn hierarchy_and_undo(editor: &mut HeadlessEditor, ui: &mut HostedSurface) -> Result<()> {
    assert_eq!(editor.app.workspace.document.targets.objects.len(), 10_000);
    let outline = editor.app.workspace.hierarchy.outline;
    assert_eq!(
        ui.widgets.tree_model(outline).unwrap().visible().len(),
        10_000
    );
    assert_residency(editor, ui);
    let original = editor.app.workspace.hierarchy.resident(ui).to_vec();
    let panel = center(ui, editor.app.workspace.hierarchy.panel);
    let first_row = editor
        .app
        .workspace
        .hierarchy
        .row(ui, 0)
        .expect("first sector");
    let third = editor
        .app
        .workspace
        .hierarchy
        .row(ui, 2)
        .expect("third-level row");
    let fourth = editor
        .app
        .workspace
        .hierarchy
        .row(ui, 3)
        .expect("fourth-level row");
    assert_eq!(ui.tree.semantic_node(third).unwrap().level, Some(2));
    assert_eq!(ui.tree.semantic_node(fourth).unwrap().level, Some(3));
    let fold = ui.widgets.tree_row_parts(third).unwrap().fold.unwrap();
    click(editor, SCENE, ui, fold);
    ui.layout(SURFACE, &mut editor.text);
    assert!(
        !ui.widgets
            .tree_model(outline)
            .unwrap()
            .row("2")
            .unwrap()
            .expanded
    );
    assert!(editor.app.workspace.hierarchy.row(ui, 3).is_none());
    click(editor, SCENE, ui, fold);
    ui.layout(SURFACE, &mut editor.text);
    assert!(editor.app.workspace.hierarchy.row(ui, 3).is_some());

    click(editor, SCENE, ui, first_row);
    native_key(
        editor,
        ui,
        Key::Named(NamedKey::End),
        None,
        Modifiers::default(),
    );
    ui.layout(SURFACE, &mut editor.text);
    assert_residency(editor, ui);
    assert!(
        editor
            .app
            .workspace
            .hierarchy
            .resident(ui)
            .iter()
            .any(|node| original.contains(node)),
        "slots recycle across the 10k model"
    );
    let last_id = editor.app.workspace.document.targets.objects.len() - 1;
    let last = editor
        .app
        .workspace
        .hierarchy
        .row(ui, last_id)
        .expect("last object returned after keyboard scrolling");
    assert_eq!(ui.tree.focused(), Some(last));
    assert!(ui.tree.pseudo_state(last).contains(PseudoState::SELECTED));
    assert_eq!(editor.app.workspace.selected, [TargetId(last_id as u64)]);
    assert!(editor.app.workspace.hierarchy.row(ui, 0).is_none());

    // Shift navigation extends the selection after the model scrolls and materializes the target.
    native_key(
        editor,
        ui,
        Key::Named(NamedKey::ArrowUp),
        None,
        Modifiers {
            shift: true,
            ..Default::default()
        },
    );
    ui.layout(SURFACE, &mut editor.text);
    let selected = editor.app.workspace.selected.clone();
    assert_eq!(
        selected,
        [TargetId((last_id - 1) as u64), TargetId(last_id as u64)]
    );
    let before =
        [last_id - 1, last_id].map(|id| editor.app.workspace.document.targets.objects[id].size);
    assert_ne!(before[0], before[1]);
    let size_node = editor
        .app
        .workspace
        .inspector
        .editor_node(model::SIZE, None)
        .expect("reflected size editor");
    let [x, y] = center(ui, size_node);
    assert_eq!(press(editor, SCENE, ui, [x, y]).target, Some(size_node));
    assert_eq!(
        motion(editor, ui, [x + 18.0, y], [18.0, 0.0]).pointer_lock,
        Some(true)
    );
    motion(editor, ui, [x + 48.0, y], [30.0, 0.0]);
    assert_eq!(editor.app.workspace.document.history.undo_len(), 0);
    let after =
        [last_id - 1, last_id].map(|id| editor.app.workspace.document.targets.objects[id].size);
    let delta = after[0] - before[0];
    assert!(delta > 0.0 && (after[1] - before[1] - delta).abs() < 1e-9);
    release(editor, SCENE, ui, [x + 48.0, y]);
    assert_eq!(editor.app.workspace.document.history.undo_len(), 1);

    wheel(editor, SCENE, ui, panel, -1_000_000.0);
    ui.layout(SURFACE, &mut editor.text);
    let first = editor.app.workspace.hierarchy.row(ui, 0).unwrap();
    click(editor, SCENE, ui, first);
    let first_size = editor.app.workspace.document.targets.objects[0].size;
    native_key(
        editor,
        ui,
        Key::Character("z".into()),
        Some("z"),
        Modifiers::PRIMARY,
    );
    assert_eq!(editor.app.workspace.document.history.undo_len(), 0);
    assert_eq!(
        [last_id - 1, last_id].map(|id| editor.app.workspace.document.targets.objects[id].size),
        before
    );
    assert_eq!(
        editor.app.workspace.document.targets.objects[0].size,
        first_size
    );
    assert!(
        editor.app.workspace.selected == [TargetId(0)],
        "unexpected selection with {} objects",
        editor.app.workspace.selected.len()
    );
    ui.layout(SURFACE, &mut editor.text);
    assert_residency(editor, ui);
    assert!(
        editor
            .app
            .workspace
            .inspector
            .editor_node(model::POSITION, Some(VectorChannel::X))
            .is_some()
    );
    Ok(())
}

fn color_actions(editor: &mut HeadlessEditor, ui: &mut HostedSurface) -> Result<()> {
    let parsed = parse_hex("#00800080").expect("valid RGBA hex");
    assert!((parsed.g - 0.21586).abs() < 0.0001 && (parsed.a - 0.50196).abs() < 0.0001);
    assert_eq!(format_hex(parsed), "#00800080");
    let launch = find(ui, "edit-tint")?;
    click(editor, SCENE, ui, launch);
    ui.layout(SURFACE, &mut editor.text);
    let plane = editor.app.workspace.studio.color.sv();
    let history = editor.app.workspace.document.history.undo_len();
    let [x, y] = center(ui, plane);
    let response = press(editor, SCENE, ui, [x, y]);
    assert_eq!(response.viewport_hit.map(|hit| hit.0), Some(plane));
    assert_eq!(
        ui.tree
            .pointer_capture(PointerId::Mouse)
            .map(|capture| capture.target),
        Some(plane)
    );
    let outside = [x - 320.0, y - 240.0];
    motion(editor, ui, outside, [-320.0, -240.0]);
    assert_eq!(editor.app.workspace.document.history.undo_len(), history);
    release(editor, SCENE, ui, outside);
    assert_eq!(
        editor.app.workspace.document.history.undo_len(),
        history + 1
    );
    assert!(ui.tree.pointer_capture(PointerId::Mouse).is_none());

    let hex = find(ui, "color-picker-hex")?;
    let before = editor.app.workspace.document.targets.objects[0].tint_revision;
    click(editor, SCENE, ui, hex);
    native_key(
        editor,
        ui,
        Key::Character("a".into()),
        Some("a"),
        Modifiers::PRIMARY,
    );
    native_key(
        editor,
        ui,
        Key::Character("x".into()),
        Some("x"),
        Modifiers::default(),
    );
    assert_eq!(ui.tree.text_edit(hex).map(|edit| edit.draft()), Some("x"));
    native_key(
        editor,
        ui,
        Key::Named(NamedKey::Escape),
        None,
        Modifiers::default(),
    );
    assert_eq!(
        editor.app.workspace.document.targets.objects[0].tint_revision,
        before
    );
    assert_eq!(
        editor.app.workspace.document.history.undo_len(),
        history + 1
    );
    native_key(
        editor,
        ui,
        Key::Character("z".into()),
        Some("z"),
        Modifiers::PRIMARY,
    );
    assert_eq!(editor.app.workspace.document.history.undo_len(), history);

    // Drive Alpha through its authored number field with a mixed red/blue selection.
    for (id, color) in [
        Color::from_srgb8(255, 0, 0, 255),
        Color::from_srgb8(0, 0, 255, 255),
    ]
    .into_iter()
    .enumerate()
    {
        editor.app.workspace.document.targets.objects[id].tint = color;
    }
    let first = editor.app.workspace.hierarchy.row(ui, 0).unwrap();
    let second = editor.app.workspace.hierarchy.row(ui, 1).unwrap();
    click(editor, SCENE, ui, first);
    native_key(
        editor,
        ui,
        Key::Named(NamedKey::ArrowDown),
        None,
        Modifiers {
            shift: true,
            ..Default::default()
        },
    );
    assert_eq!(editor.app.workspace.selected, [TargetId(0), TargetId(1)]);
    let before = [0, 1].map(|id| editor.app.workspace.document.targets.objects[id].tint);
    assert_ne!(before[0], before[1]);
    ui.layout(SURFACE, &mut editor.text);
    click(editor, SCENE, ui, launch);
    ui.layout(SURFACE, &mut editor.text);
    let panel = editor.app.workspace.studio.color.panel();
    let input = find_label(ui, panel, "Alpha").ok_or("Alpha number input")?;
    click(editor, SCENE, ui, input);
    native_key(
        editor,
        ui,
        Key::Character("a".into()),
        Some("a"),
        Modifiers::PRIMARY,
    );
    for text in ["0", ".", "5"] {
        native_key(
            editor,
            ui,
            Key::Character(text.into()),
            Some(text),
            Modifiers::default(),
        );
    }
    native_key(
        editor,
        ui,
        Key::Named(NamedKey::Enter),
        Some("\r"),
        Modifiers::default(),
    );
    for (id, color) in before.into_iter().enumerate() {
        assert_eq!(
            editor.app.workspace.document.targets.objects[id].tint,
            color.modulate_alpha(0.5)
        );
    }
    assert_eq!(
        editor.app.workspace.document.history.undo_len(),
        history + 1
    );
    native_key(
        editor,
        ui,
        Key::Character("z".into()),
        Some("z"),
        Modifiers::PRIMARY,
    );
    assert_eq!(
        [0, 1].map(|id| editor.app.workspace.document.targets.objects[id].tint),
        before
    );
    click(editor, SCENE, ui, second);
    click(editor, SCENE, ui, first);
    ui.layout(SURFACE, &mut editor.text);
    Ok(())
}

fn pixel_at(point: [f32; 2]) -> ([usize; 2], [f32; 2]) {
    let indices = point.map(|value| value.floor() as usize);
    (indices, indices.map(|index| index as f32 + 0.5))
}

fn rgba_at(pixels: &[u8], [x, y]: [usize; 2]) -> [u8; 4] {
    assert!(x < SIZE[0] as usize && y < SIZE[1] as usize);
    let offset = (y * SIZE[0] as usize + x) * 4;
    pixels[offset..offset + 4].try_into().unwrap()
}

fn color_sample_pixels(ui: &HostedSurface, plane: NodeId) -> Result<[[usize; 2]; 2]> {
    // This offscreen surface uses one physical pixel per logical pixel.
    let bounds = ui.tree.visual_bounds(plane).expect("laid-out SV plane");
    assert_eq!([bounds.width, bounds.height], [161.0; 2]);
    let material = find(ui, "color-picker-sv-material")?;
    assert_eq!(ui.tree.visual_bounds(material), Some(bounds));
    let middle = center(ui, plane);
    let (sv, sv_center) = pixel_at(middle);
    assert_eq!(
        sv_center, middle,
        "SV midpoint must be a physical pixel center"
    );
    let hue_bar = find(ui, "color-picker-hue-material")?;
    let bounds = ui.tree.visual_bounds(hue_bar).expect("laid-out Hue bar");
    let red_yellow_midpoint = bounds.width / 12.0;
    let (hue, hue_center) = pixel_at([bounds.x + red_yellow_midpoint, center(ui, hue_bar)[1]]);
    assert_eq!(
        hue_center[0] - bounds.x,
        red_yellow_midpoint,
        "Hue sample must be at 30°"
    );
    Ok([sv, hue])
}

fn offset_color_panel(ui: &mut HostedSurface, panel: NodeId) -> Result<()> {
    let _ = ui.tree.node_mut(panel)?.set_transform(Transform2d {
        translate: [-0.25, 0.25],
        ..Default::default()
    })?;
    Ok(())
}

fn fractional_sv_pixel(ui: &HostedSurface, plane: NodeId) -> ([usize; 2], [f32; 2], Color) {
    let bounds = ui
        .tree
        .visual_bounds(plane)
        .expect("fractionally positioned SV plane");
    assert_eq!([bounds.x.fract(), bounds.y.fract()], [0.75, 0.25]);
    let (sample, point) = pixel_at([bounds.x + 58.0, bounds.y + 81.0]);
    let saturation = (point[0] - bounds.x) / bounds.width;
    let value = 1.0 - (point[1] - bounds.y) / bounds.height;
    (
        sample,
        point,
        Hsv::new(0.0, saturation, value).to_color(1.0),
    )
}

fn color_readback(
    editor: &mut HeadlessEditor,
    ui: &mut HostedSurface,
    gpu: &mut Gpu,
) -> Result<()> {
    let object = &mut editor.app.workspace.document.targets.objects[0];
    object.tint = Color::from_srgb8(255, 0, 0, 255);
    editor.app.workspace.refresh_inspector(ui)?;
    let launch = find(ui, "edit-tint")?;
    click(editor, SCENE, ui, launch);
    gpu.frame(editor, SCENE, ui)?;
    let plane = editor.app.workspace.studio.color.sv();
    let [sv, hue] = color_sample_pixels(ui, plane)?;
    let pixels = gpu.pixels()?;
    assert_eq!(
        rgba_at(&pixels, sv),
        [0x80, 0x40, 0x40, 0xff],
        "Studio SV plane sRGB readback"
    );
    assert_eq!(
        rgba_at(&pixels, hue),
        [0xff, 0x80, 0x00, 0xff],
        "Studio Hue bar at 30°"
    );

    click(editor, SCENE, ui, plane);
    assert_eq!(
        format_hex(editor.app.workspace.document.targets.objects[0].tint),
        "#804040"
    );
    let panel = editor.app.workspace.studio.color.panel();
    offset_color_panel(ui, panel)?;
    gpu.frame(editor, SCENE, ui)?;
    let (sample, point, expected) = fractional_sv_pixel(ui, plane);
    let pixels = gpu.pixels()?;
    let [r, g, b, a] = rgba_at(&pixels, sample);
    assert_eq!(
        format!("#{r:02X}{g:02X}{b:02X}"),
        format_hex(expected).as_str(),
        "SV GPU pixel {sample:?} at physical center {point:?} must match CPU HSV"
    );
    assert_eq!(a, 0xff);
    let _ = ui
        .tree
        .node_mut(panel)?
        .set_transform(Transform2d::default())?;
    native_key(
        editor,
        ui,
        Key::Character("z".into()),
        Some("z"),
        Modifiers::PRIMARY,
    );
    gpu.frame(editor, SCENE, ui)?;
    Ok(())
}

#[test]
fn inspector_tint_swatch_opens_picker_without_crowding_the_channel_editors() -> Result<()> {
    use fret_core::{
        NodeKind,
        layout::{AvailableSpace, Direction},
    };

    let (mut editor, mut ui, _, _) = HeadlessEditor::new()?;
    let inspector = &editor.app.workspace.inspector;
    let swatch = ui
        .tree
        .find_by_key(inspector.root, "color-swatch")
        .ok_or("Tint swatch")?;
    let editors = ui.tree.parent(swatch).ok_or("Tint editors")?;
    let control = ui
        .tree
        .visual_bounds(editors)
        .ok_or("Tint control bounds")?;
    let swatch_bounds = ui.tree.visual_bounds(swatch).ok_or("Tint swatch bounds")?;
    assert_eq!(swatch_bounds.width, 18.0);
    let mut right = swatch_bounds.x + swatch_bounds.width;
    let mut channel_width = None;
    for (channel, expected) in [
        (VectorChannel::X, "0.67"),
        (VectorChannel::Y, "0.07"),
        (VectorChannel::Z, "0.06"),
        (VectorChannel::W, "1.00"),
    ] {
        let node = inspector
            .editor_node(model::TINT, Some(channel))
            .ok_or("Tint channel editor")?;
        assert!(matches!(ui.tree.kind(node), Some(NodeKind::Text(text)) if text == expected));
        let boxes = ui.tree.box_model(node).ok_or("Tint channel bounds")?;
        let bounds = boxes.border;
        assert!(bounds.x >= right);
        right = bounds.x + bounds.width;
        assert!(control.contains(right, bounds.y + bounds.height));
        assert!((bounds.width - *channel_width.get_or_insert(bounds.width)).abs() < 0.01);
        let text_style = ui
            .tree
            .text_style(node)
            .ok_or("Tint channel text style")?
            .resolve(Direction::Ltr, None, 16.0);
        let (width, _) = editor.text.measure_intrinsic(
            (ui.tree.id(), node),
            expected,
            text_style,
            AvailableSpace::MaxContent,
            1.0,
        );
        assert!(width <= boxes.content.width, "{channel:?} clips {expected}");
    }
    click(&mut editor, SCENE, &mut ui, swatch);
    assert!(
        ui.tree
            .layers()
            .contains(editor.app.workspace.studio.color.panel())
    );
    Ok(())
}

#[test]
fn fractional_sv_pixel_agrees_with_pointer_sampling_at_the_physical_center() -> Result<()> {
    let (mut editor, mut ui, _, _) = HeadlessEditor::new()?;
    editor.app.workspace.document.targets.objects[0].tint = Color::from_srgb8(255, 0, 0, 255);
    editor.app.workspace.refresh_inspector(&mut ui)?;
    let launch = find(&ui, "edit-tint")?;
    click(&mut editor, SCENE, &mut ui, launch);
    let plane = editor.app.workspace.studio.color.sv();
    offset_color_panel(&mut ui, editor.app.workspace.studio.color.panel())?;
    ui.layout(SURFACE, &mut editor.text);
    let (_, point, expected) = fractional_sv_pixel(&ui, plane);
    assert_eq!(format_hex(expected), "#7E5151");
    assert_eq!(
        press(&mut editor, SCENE, &mut ui, point).target,
        Some(plane)
    );
    release(&mut editor, SCENE, &mut ui, point);
    assert_eq!(
        format_hex(editor.app.workspace.document.targets.objects[0].tint),
        format_hex(expected)
    );
    Ok(())
}

fn asset_drop(
    editor: &mut HeadlessEditor,
    scene: &mut HostedSurface,
    preview: &mut HostedSurface,
    asset_id: AssetId,
    field: &str,
    delete_in_flight: bool,
) -> Result<Option<bool>> {
    let key = asset_id.0.to_string();
    let source = scene
        .tree
        .children(find(scene, "grid")?)
        .iter()
        .find_map(|&tile| {
            let node = scene.tree.find_by_key(tile, "tile")?;
            let kind = scene.tree.authored_semantics(node)?.label.as_deref()?;
            let expected = editor
                .app
                .workspace
                .studio
                .catalog
                .get(asset_id)?
                .name
                .as_str();
            (kind == expected).then_some(node)
        })
        .ok_or_else(|| format!("AssetGrid tile {key}"))?;
    let [x, y] = center(scene, source);
    press(editor, SCENE, scene, [x, y]);
    motion(editor, scene, [x + 12.0, y], [12.0, 0.0]);
    let session = scene
        .tree
        .take_drag_session()
        .ok_or("project asset drag started")?;
    assert_eq!(session.payload().handles.as_slice(), [asset_id.0]);
    let target = editor
        .app
        .preview
        .inspector
        .editor_node(field, None)
        .ok_or("Preview mesh field")?;
    let point = center(preview, target);
    assert!(
        preview
            .tree
            .resume_drag_session(preview.root, session, point)
            .is_ok()
    );
    if delete_in_flight {
        editor
            .app
            .workspace
            .studio
            .catalog
            .remove(asset_id)
            .expect("asset existed at pickup");
    }
    let event = InputEvent::PointerUp {
        id: PointerId::Mouse,
        button: PointerButton::Primary,
        point,
    };
    let mut response =
        preview
            .widgets
            .dispatch(&mut preview.tree, preview.root, event, Default::default());
    let foreign = preview
        .tree
        .pending_actions()
        .iter()
        .find_map(|action| match action {
            UiAction::DragDrop {
                source,
                target: actual,
                ..
            } if *actual == target => Some(source.is_none()),
            _ => None,
        });
    editor.app.preview.actions(
        preview,
        &editor.app.workspace.studio.catalog,
        &mut editor.app.workspace.document,
        &mut response,
    )?;
    scene.tree.flush_drag_events();
    let _ = scene.store.drain_actions(&mut scene.tree);
    preview.layout(super::screen([432, 400]), &mut editor.text);
    Ok(foreign)
}

fn asset_assignments(
    editor: &mut HeadlessEditor,
    scene: &mut HostedSurface,
    preview: &mut HostedSurface,
) -> Result<()> {
    let read = |editor: &HeadlessEditor| {
        let document = &editor.app.workspace.document;
        (
            document.targets.preview.mesh_revision,
            document.history.undo_len(),
        )
    };
    let before = read(editor);
    assert_eq!(
        asset_drop(editor, scene, preview, STAGE, model::MESH, false)?,
        Some(true)
    );
    assert_eq!(read(editor), (before.0 + 1, before.1 + 1));
    assert_eq!(editor.app.workspace.document.targets.preview.mesh, "stage");
    let accepted = read(editor);
    assert_eq!(
        asset_drop(editor, scene, preview, OPTICS, model::MESH, false)?,
        Some(true)
    );
    assert_eq!(read(editor), accepted, "wrong asset type");
    assert_eq!(
        asset_drop(editor, scene, preview, STAGE, model::SOURCE_MESH, false)?,
        None
    );
    assert_eq!(read(editor), accepted, "read-only asset property");
    let asset = editor
        .app
        .workspace
        .studio
        .catalog
        .get(PROXY_MESH)
        .unwrap()
        .clone();
    // Deletion between pickup and drop invalidates even a previously valid ID.
    assert_eq!(
        asset_drop(editor, scene, preview, PROXY_MESH, model::MESH, true)?,
        Some(true)
    );
    assert_eq!(read(editor), accepted, "deleted project asset");
    editor.app.workspace.studio.catalog.insert(asset)?;
    let trigger = editor
        .app
        .preview
        .inspector
        .editor_node(model::MESH, None)
        .unwrap();
    assert!(preview.tree.set_focus_in(preview.root, trigger));
    surface_key(
        editor,
        PREVIEW,
        preview,
        Key::Character("z".into()),
        Some("z"),
        Modifiers::PRIMARY,
    );
    assert!(
        editor
            .app
            .workspace
            .document
            .targets
            .preview
            .mesh
            .is_empty()
    );
    assert_eq!(editor.app.workspace.document.history.undo_len(), before.1);
    assert_eq!(preview.tree.focused(), Some(trigger));

    surface_key(
        editor,
        PREVIEW,
        preview,
        Key::Character("z".into()),
        Some("z"),
        Modifiers {
            shift: true,
            ..Modifiers::PRIMARY
        },
    );
    assert_eq!(editor.app.workspace.document.targets.preview.mesh, "stage");
    assert_eq!(
        editor.app.workspace.document.history.undo_len(),
        before.1 + 1
    );
    assert_eq!(preview.tree.focused(), Some(trigger));
    surface_key(
        editor,
        PREVIEW,
        preview,
        Key::Character("z".into()),
        Some("z"),
        Modifiers::PRIMARY,
    );
    assert!(
        editor
            .app
            .workspace
            .document
            .targets
            .preview
            .mesh
            .is_empty()
    );

    click(editor, PREVIEW, preview, trigger);
    preview.layout(super::screen([432, 400]), &mut editor.text);
    let results = find(preview, "asset-picker-results")?;
    assert_eq!(
        preview.widgets.tree_model(results).unwrap().visible().len(),
        2
    );
    let search = find(preview, "asset-picker-search")?;
    click(editor, PREVIEW, preview, search);
    for key in ["S", "T", "A"] {
        surface_key(
            editor,
            PREVIEW,
            preview,
            Key::Character(key.into()),
            Some(key),
            Modifiers::default(),
        );
    }
    preview.layout(super::screen([432, 400]), &mut editor.text);
    assert_eq!(
        preview.widgets.tree_model(results).unwrap().visible().len(),
        1
    );
    let row = preview
        .widgets
        .tree_row(results, &STAGE.0.to_string())
        .ok_or("search result Stage")?;
    click(editor, PREVIEW, preview, row);
    assert_eq!(editor.app.workspace.document.targets.preview.mesh, "stage");
    click(editor, PREVIEW, preview, trigger);
    preview.layout(super::screen([432, 400]), &mut editor.text);
    let clear = find(preview, "asset-picker-clear")?;
    click(editor, PREVIEW, preview, clear);
    assert!(
        editor
            .app
            .workspace
            .document
            .targets
            .preview
            .mesh
            .is_empty()
    );
    assert_eq!(
        editor.app.workspace.document.history.undo_len(),
        before.1 + 2
    );
    Ok(())
}

fn console(editor: &mut HeadlessEditor, ui: &mut HostedSurface, gpu: &mut Gpu) -> Result<()> {
    let (stats, _) = gpu.frame(editor, CONSOLE, ui)?;
    assert_eq!(stats.external_textures, 0);
    assert!(stats.glyph_instances > 200);
    assert!((1..=45).contains(&editor.app.console.rows.pool.len()));
    assert_eq!(
        editor.app.console.rows.offset,
        editor.app.console.rows.limit()
    );
    assert!(editor.app.console.rows.pool.get(&(LOG_COUNT - 1)).is_some());

    let append = find(ui, "append")?;
    let mode = find(ui, "row_mode")?;
    let latest = find(ui, "latest")?;
    click(editor, CONSOLE, ui, append);
    gpu.frame(editor, CONSOLE, ui)?;
    assert_eq!(editor.app.console.count, LOG_COUNT + 1);
    assert_eq!(
        editor.app.console.rows.offset,
        editor.app.console.rows.limit()
    );
    assert!(editor.app.console.rows.pool.get(&LOG_COUNT).is_some());

    let panel = center(ui, editor.app.console.rows.panel);
    wheel(editor, CONSOLE, ui, panel, -620.0);
    gpu.frame(editor, CONSOLE, ui)?;
    let reading = editor.app.console.rows.offset;
    let first = editor.app.console.rows.axis.lookup(reading);
    click(editor, CONSOLE, ui, append);
    gpu.frame(editor, CONSOLE, ui)?;
    assert_eq!(editor.app.console.count, LOG_COUNT + 2);
    assert_eq!(editor.app.console.rows.offset, reading);

    click(editor, CONSOLE, ui, mode);
    gpu.frame(editor, CONSOLE, ui)?;
    assert!(!editor.app.console.variable);
    assert_eq!(
        editor
            .app
            .console
            .rows
            .axis
            .lookup(editor.app.console.rows.offset),
        first
    );
    click(editor, CONSOLE, ui, latest);
    click(editor, CONSOLE, ui, append);
    gpu.frame(editor, CONSOLE, ui)?;
    assert_eq!(editor.app.console.count, LOG_COUNT + 3);
    assert_eq!(
        editor.app.console.rows.offset,
        editor.app.console.rows.limit()
    );
    assert!(editor.app.console.rows.pool.get(&(LOG_COUNT + 2)).is_some());
    click(editor, CONSOLE, ui, mode);
    gpu.frame(editor, CONSOLE, ui)?;
    assert!(editor.app.console.variable);
    assert_eq!(
        editor.app.console.rows.offset,
        editor.app.console.rows.limit()
    );
    Ok(())
}

fn visual_inspector(
    editor: &mut HeadlessEditor,
    ui: &mut HostedSurface,
    gpu: &mut Gpu,
) -> Result<()> {
    let toggle = find_label(ui, ui.root, "Inspect UI").ok_or("Inspect UI button")?;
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
        .app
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
    let viewport = editor.app.workspace.viewport;
    let point = center(ui, viewport);
    assert!(press(editor, SCENE, ui, point).consumed);
    release(editor, SCENE, ui, point);
    assert_eq!(
        editor.app.workspace.visual.as_ref().unwrap().selected(),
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
    assert!(
        ui.tree
            .parent(editor.app.workspace.inspector.root)
            .is_some()
    );
    let close = find_control(ui, "Close");
    assert!(editor.text.semantic_lines(&ui.tree, close).next().is_some());
    click(editor, SCENE, ui, close);
    assert!(editor.app.workspace.visual.is_none());
    assert!(editor.text.semantic_lines(&ui.tree, close).next().is_none());
    gpu.frame(editor, SCENE, ui)?;
    Ok(())
}

fn benchmark_scroll(
    editor: &mut HeadlessEditor,
    id: SurfaceId,
    ui: &mut HostedSurface,
    panel: NodeId,
    dy: f32,
    frame: usize,
) -> Result<()> {
    let event = wheel_event(center(ui, panel), dy);
    ui.prepare_input_layout(
        id,
        &event,
        frame_input(ui.root),
        &mut editor.text,
        &mut editor.app,
    )?;
    let before = ui.tree.scroll_offset(panel);
    let response = dispatch(editor, id, ui, event);
    if id == SCENE && ui.tree.scroll_offset(panel) == before {
        return Err(
            format!("Outliner did not scroll on benchmark frame {frame} at {before:?}").into(),
        );
    }
    if !response.consumed {
        return Err(format!("wheel input was unhandled on benchmark frame {frame}").into());
    }
    Ok(())
}

fn benchmark(
    editor: &mut HeadlessEditor,
    id: SurfaceId,
    ui: &mut HostedSurface,
    gpu: &mut Gpu,
    enforce: bool,
) -> Result<()> {
    const WARMUP: usize = 16;
    const SAMPLES: usize = 120;
    let (name, panel) = if id == SCENE {
        ("scene + hierarchy", editor.app.workspace.hierarchy.panel)
    } else {
        ("variable console", editor.app.console.rows.panel)
    };
    if id == SCENE {
        let midpoint = ui.tree.scroll_limit(panel).map(|limit| limit * 0.5);
        let _ = ui.tree.set_scroll_offset(panel, midpoint);
    }
    let mut cpu = Vec::with_capacity(SAMPLES);
    let mut total = Vec::with_capacity(SAMPLES);
    let mut draws = 0;
    let mut nodes = 0;
    for step in 0..WARMUP + SAMPLES {
        let start = Instant::now();
        let direction = if step % 32 < 16 { 1.0 } else { -1.0 };
        if id == SCENE {
            editor.app.workspace.camera.orbit(1.25, direction * 0.25);
            editor.app.workspace.scene_dirty = true;
        }
        benchmark_scroll(
            editor,
            id,
            ui,
            panel,
            direction * if id == SCENE { 24.0 } else { -36.0 },
            step + 1,
        )?;
        let (stats, submission) = gpu.frame(editor, id, ui)?;
        let encoded = start.elapsed();
        gpu.wait(submission)?;
        let completed = start.elapsed();
        if id == SCENE {
            assert_residency(editor, ui);
        }
        if step >= WARMUP {
            cpu.push(encoded);
            total.push(completed);
            draws = draws.max(stats.draw_calls);
            nodes = nodes.max(ui.tree.len());
        }
    }
    cpu.sort_unstable();
    total.sort_unstable();
    let p95 = SAMPLES * 95 / 100 - 1;
    let ms = |time: Duration| time.as_secs_f64() * 1000.0;
    println!(
        "{name}: {WARMUP} warmup + {SAMPLES} frames, CPU submit p95 {:.3} ms, submit + GPU wait p95 {:.3} ms, max {draws} UI draw calls and {nodes} resident nodes",
        ms(cpu[p95]),
        ms(total[p95])
    );
    if enforce && id == SCENE && total[p95] > Duration::from_micros(8_330) {
        return Err(format!(
            "10k TreeOutliner exceeded the 120 Hz budget: {:.3} ms p95",
            ms(total[p95])
        )
        .into());
    }
    Ok(())
}

pub(super) fn run(enforce_budget: bool, dump_dir: Option<std::path::PathBuf>) -> Result<()> {
    let (mut editor, mut scene, mut logs, mut preview) = HeadlessEditor::new()?;
    let enforce = enforce_budget || !cfg!(debug_assertions);
    let instance = wgpu::Instance::default();
    let adapter = pollster::block_on(instance.request_adapter(&Default::default()))?;
    let info = adapter.get_info();
    let profile = if cfg!(debug_assertions) {
        "debug"
    } else {
        "release"
    };
    println!(
        "editor offscreen: {} ({:?}, {:?}), {profile}, {}×{}, 120 Hz budget {}",
        info.name,
        info.backend,
        info.device_type,
        SIZE[0],
        SIZE[1],
        if enforce {
            "enforced"
        } else {
            "diagnostic only"
        },
    );
    let mut gpu = Gpu::new(&adapter)?;
    if let Some(dir) = &dump_dir {
        let (_, sub) = gpu.frame(&mut editor, SCENE, &mut scene)?;
        gpu.wait(sub)?;
        gpu.dump_png(&dir.join("editor-scene.png"))?;
        let (_, sub) = gpu.frame(&mut editor, CONSOLE, &mut logs)?;
        gpu.wait(sub)?;
        gpu.dump_png(&dir.join("editor-console.png"))?;
        let (_, sub) = gpu.frame(&mut editor, PREVIEW, &mut preview)?;
        gpu.wait(sub)?;
        gpu.dump_png(&dir.join("editor-preview.png"))?;
    }
    viewport(&mut editor, &mut scene, &mut gpu)?;
    hierarchy_and_undo(&mut editor, &mut scene)?;
    color_actions(&mut editor, &mut scene)?;
    color_readback(&mut editor, &mut scene, &mut gpu)?;
    asset_assignments(&mut editor, &mut scene, &mut preview)?;
    console(&mut editor, &mut logs, &mut gpu)?;
    benchmark(&mut editor, SCENE, &mut scene, &mut gpu, enforce)?;
    benchmark(&mut editor, CONSOLE, &mut logs, &mut gpu, false)?;
    visual_inspector(&mut editor, &mut scene, &mut gpu)?;
    if enforce {
        println!("EDITOR_HEADLESS_OK (120 Hz budget passed)");
    } else {
        println!("EDITOR_HEADLESS_SMOKE_OK (120 Hz budget diagnostic only)");
    }
    Ok(())
}

#[test]
fn color_picker_keyboard_opens_on_hue_tabs_inside_and_restores_trigger() -> Result<()> {
    let (mut editor, mut ui, _, _) = HeadlessEditor::new()?;
    let trigger = find(&ui, "edit-tint")?;
    assert!(ui.tree.set_focus_in(ui.root, trigger));
    native_key(
        &mut editor,
        &mut ui,
        Key::Named(NamedKey::Enter),
        None,
        Modifiers::default(),
    );
    let hue = find(&ui, "color-picker-hue")?;
    let color = &editor.app.workspace.studio.color;
    let panel = color.panel();
    assert!(ui.tree.layers().contains(panel));
    let style = ui.tree.style(hue).unwrap();
    assert_eq!(
        ui.tree.focused(),
        Some(hue),
        "focused={:?}, hue autofocus={}, flags={:?}",
        ui.tree.focused().and_then(|node| ui.tree.key(node)),
        style.autofocus,
        ui.tree.semantic_flags(hue)
    );
    ui.layout(SURFACE, &mut editor.text);
    let _ = color_sample_pixels(&ui, color.sv())?;
    native_key(
        &mut editor,
        &mut ui,
        Key::Named(NamedKey::Tab),
        None,
        Modifiers::default(),
    );
    assert_ne!(ui.tree.focused(), Some(hue));
    assert!(
        std::iter::successors(ui.tree.focused(), |&node| ui.tree.parent(node))
            .any(|node| node == panel)
    );
    native_key(
        &mut editor,
        &mut ui,
        Key::Named(NamedKey::Escape),
        None,
        Modifiers::default(),
    );
    assert!(!ui.tree.layers().contains(panel));
    assert_eq!(ui.tree.focused(), Some(trigger));
    Ok(())
}

#[test]
fn asset_picker_keyboard_opens_on_search_filters_tabs_and_restores_trigger() -> Result<()> {
    let (mut editor, _, _, mut ui) = HeadlessEditor::new()?;
    let trigger = editor
        .app
        .preview
        .inspector
        .editor_node(model::MESH, None)
        .unwrap();
    assert!(ui.tree.set_focus_in(ui.root, trigger));
    let key = |editor: &mut HeadlessEditor, ui: &mut HostedSurface, named| {
        surface_key(
            editor,
            PREVIEW,
            ui,
            Key::Named(named),
            None,
            Modifiers::default(),
        );
    };
    key(&mut editor, &mut ui, NamedKey::Enter);
    let search = find(&ui, "asset-picker-search")?;
    let results = find(&ui, "asset-picker-results")?;
    let panel = find(&ui, "asset-picker-panel")?;
    assert_eq!(ui.tree.focused(), Some(search));
    assert_eq!(ui.widgets.tree_model(results).unwrap().visible().len(), 2);
    for letter in ["s", "t", "a"] {
        surface_key(
            &mut editor,
            PREVIEW,
            &mut ui,
            Key::Character(letter.into()),
            Some(letter),
            Modifiers::default(),
        );
    }
    ui.layout(super::screen([432, 400]), &mut editor.text);
    assert_eq!(ui.widgets.tree_model(results).unwrap().visible().len(), 1);
    key(&mut editor, &mut ui, NamedKey::Tab);
    assert_ne!(ui.tree.focused(), Some(search));
    assert!(
        std::iter::successors(ui.tree.focused(), |&node| ui.tree.parent(node))
            .any(|node| node == panel)
    );
    key(&mut editor, &mut ui, NamedKey::Escape);
    assert!(!ui.tree.layers().contains(panel));
    assert_eq!(ui.tree.focused(), Some(trigger));
    assert!(
        editor
            .app
            .workspace
            .document
            .targets
            .preview
            .mesh
            .is_empty()
    );
    Ok(())
}

#[test]
fn outliner_benchmark_requires_scroll_motion() -> Result<()> {
    let (mut editor, mut ui, _, _) = HeadlessEditor::new()?;
    let panel = editor.app.workspace.hierarchy.panel;
    let error = benchmark_scroll(&mut editor, SCENE, &mut ui, panel, -24.0, 1).unwrap_err();
    assert!(error.to_string().contains("Outliner did not scroll"));
    for frame in 1..=16 {
        benchmark_scroll(&mut editor, SCENE, &mut ui, panel, 24.0, frame)?;
    }
    assert_eq!(ui.tree.scroll_offset(panel)[1], 16.0 * 24.0);
    Ok(())
}

#[test]
fn editor_studio_routes_headless_cpu_interactions() -> Result<()> {
    let (mut editor, mut scene, _, mut preview) = HeadlessEditor::new()?;
    hierarchy_and_undo(&mut editor, &mut scene)?;
    color_actions(&mut editor, &mut scene)?;
    asset_assignments(&mut editor, &mut scene, &mut preview)?;
    Ok(())
}

#[test]
fn undo_toolbar_uses_the_registered_command_availability() -> Result<()> {
    let (editor, mut ui, _, _) = HeadlessEditor::new()?;
    let button = super::find(&ui, "undo")?;
    let action = ui.store.action_interner_mut().intern("editor.undo");
    let context = ui
        .tree
        .capture_command_context(ui.root, fret_core::SeatId::PRIMARY, None)
        .unwrap();
    assert_eq!(
        ui.tree.evaluate_command(action, &context, None),
        fret_core::CommandAvailability::Disabled {
            reason: Some("editor.history.empty".into())
        }
    );
    assert!(
        ui.tree
            .semantic_flags(button)
            .contains(fret_core::semantics::SemanticsFlags::DISABLED)
    );
    let point = center(&ui, button);
    for event in [
        InputEvent::PointerDown {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point,
        },
        InputEvent::PointerUp {
            id: PointerId::Mouse,
            button: PointerButton::Primary,
            point,
        },
    ] {
        let _ = ui
            .widgets
            .dispatch(&mut ui.tree, ui.root, event, Default::default());
    }
    assert!(ui.store.drain_actions(&mut ui.tree).is_empty());
    assert_eq!(editor.app.workspace.document.history.undo_len(), 0);
    Ok(())
}

#[test]
fn inspect_toolbar_revalidates_and_dispatches_the_command() -> Result<()> {
    let (mut editor, mut ui, _, _) = HeadlessEditor::new()?;
    let button = find_label(&ui, ui.root, "Inspect UI").expect("Inspect UI button");
    let action = ui
        .store
        .action_interner_mut()
        .intern("editor.visual_inspector");
    let descriptor = ui.tree.commands().get(action).unwrap().clone();
    ui.tree
        .commands_mut()
        .register(descriptor.clone().with_enablement(|_, _, _| false));
    click(&mut editor, SCENE, &mut ui, button);
    assert!(editor.app.workspace.visual.is_none());

    ui.tree.commands_mut().register(descriptor);
    click(&mut editor, SCENE, &mut ui, button);
    assert!(editor.app.workspace.visual.is_some());
    Ok(())
}

#[test]
fn editor_command_menu_only_closes_after_preflight() -> Result<()> {
    let (mut editor, mut ui, _, _) = HeadlessEditor::new()?;
    ui.layout(SURFACE, &mut editor.text);
    let file = find_label(&ui, ui.root, "File").expect("File trigger");
    click(&mut editor, SCENE, &mut ui, file);
    ui.layout(SURFACE, &mut editor.text);
    let panel = ui
        .tree
        .surface_layers(ui.root)
        .rfind(|layer| layer.anchor == Some(file))
        .expect("File menu")
        .root;
    let item = find_label(&ui, panel, "Set save point").expect("Save point command");
    assert!(ui.tree.set_focus_in(ui.root, item));
    let action = ui.store.action_interner_mut().intern("editor.mark_saved");
    let descriptor = fret_core::CommandDescriptor::new(action, "Set save point");
    ui.tree
        .commands_mut()
        .register(descriptor.clone().with_enablement(|_, _, _| false));
    native_key(
        &mut editor,
        &mut ui,
        Key::Named(NamedKey::Enter),
        None,
        Modifiers::default(),
    );
    assert!(ui.tree.layers().contains(panel));
    assert_eq!(ui.tree.focused(), Some(item));
    assert_ne!(
        super::get_str(&ui.store, "editor.status"),
        Some("Save point set")
    );
    ui.tree.commands_mut().register(descriptor);
    native_key(
        &mut editor,
        &mut ui,
        Key::Named(NamedKey::Enter),
        None,
        Modifiers::default(),
    );
    assert!(!ui.tree.layers().contains(panel));
    assert_eq!(
        super::get_str(&ui.store, "editor.status"),
        Some("Save point set")
    );
    Ok(())
}

#[test]
fn editor_studio_context_menu_and_reparent_use_the_focused_model_entity() -> Result<()> {
    let (mut editor, mut ui, _, mut preview) = HeadlessEditor::new()?;
    let root = ui.root;
    let outline = editor.app.workspace.hierarchy.outline;
    let row = editor.app.workspace.hierarchy.row(&ui, 4).unwrap();
    assert!(ui.tree.set_focus_in(root, row));
    native_key(
        &mut editor,
        &mut ui,
        Key::Named(NamedKey::ContextMenu),
        None,
        Modifiers::default(),
    );
    ui.layout(SURFACE, &mut editor.text);
    let popup = ui
        .tree
        .surface_layers(root)
        .find(|layer| ui.tree.key(layer.root) == Some("context-panel"))
        .expect("keyboard ContextMenu")
        .root;
    let rename = find_label(&ui, popup, "Rename").unwrap();
    click(&mut editor, SCENE, &mut ui, rename);
    assert_eq!(super::get_str(&ui.store, "editor.rename_key"), Some("4"));
    ui.layout(SURFACE, &mut editor.text);
    native_key(
        &mut editor,
        &mut ui,
        Key::Named(NamedKey::Escape),
        None,
        Modifiers::default(),
    );
    ui.layout(SURFACE, &mut editor.text);

    let row = editor.app.workspace.hierarchy.row(&ui, 4).unwrap();
    let destination = editor.app.workspace.hierarchy.row(&ui, 5).unwrap();
    let from = center(&ui, row);
    let mut to = center(&ui, destination);
    to[1] += 10.0;
    press(&mut editor, SCENE, &mut ui, from);
    motion(&mut editor, &mut ui, to, [to[0] - from[0], to[1] - from[1]]);
    release(&mut editor, SCENE, &mut ui, to);
    let parent = |ui: &HostedSurface| {
        ui.widgets
            .tree_model(outline)
            .unwrap()
            .row("4")
            .unwrap()
            .parent
            .as_ref()
            .unwrap()
            .to_string()
    };
    assert_eq!(parent(&ui), "1");
    assert_eq!(editor.app.workspace.document.history.undo_len(), 1);
    native_key(
        &mut editor,
        &mut ui,
        Key::Character("z".into()),
        Some("z"),
        Modifiers::PRIMARY,
    );
    assert_eq!(parent(&ui), "2");
    assert_eq!(editor.app.workspace.document.history.undo_len(), 0);

    let trigger = editor
        .app
        .preview
        .inspector
        .editor_node(model::MESH, None)
        .unwrap();
    assert!(preview.tree.set_focus_in(preview.root, trigger));
    surface_key(
        &mut editor,
        PREVIEW,
        &mut preview,
        Key::Character("z".into()),
        Some("z"),
        Modifiers {
            shift: true,
            ..Modifiers::PRIMARY
        },
    );
    assert!(editor.app.workspace.sync_preview_history(&mut ui)?);
    assert_eq!(parent(&ui), "1");
    assert_eq!(editor.app.workspace.document.history.undo_len(), 1);
    assert_eq!(preview.tree.focused(), Some(trigger));
    Ok(())
}

#[test]
fn editor_batch_delete_updates_the_tree_and_document() -> Result<()> {
    let (mut editor, mut ui, _, _) = HeadlessEditor::new()?;
    editor
        .app
        .workspace
        .delete(&mut ui, &["1".into(), "3".into(), "12".into()])?;
    let model = ui
        .widgets
        .tree_model(editor.app.workspace.hierarchy.outline)
        .unwrap();
    for removed in [1, 2, 3, 4, 5, 6, 7, 12, 13, 14] {
        assert!(model.row(&removed.to_string()).is_none());
        assert!(!editor.app.workspace.document.targets.objects[removed].alive);
    }
    for retained in [0, 8, 9, 10, 11, 15] {
        assert!(model.row(&retained.to_string()).is_some());
        assert!(editor.app.workspace.document.targets.objects[retained].alive);
    }
    assert!(editor.app.workspace.selected.is_empty());
    Ok(())
}

#[test]
fn editor_log_console_filters_the_virtual_source() -> Result<()> {
    let (mut editor, _, mut ui, _) = HeadlessEditor::new()?;
    editor.app.prepare_console(&mut ui);
    ui.layout(SURFACE, &mut editor.text);
    assert_eq!(editor.app.console.rows.axis.item_count(), LOG_COUNT);
    let search = find(&ui, "search")?;
    click(&mut editor, CONSOLE, &mut ui, search);
    for key in ["M", "I", "S", "S", "I", "N", "G"] {
        surface_key(
            &mut editor,
            CONSOLE,
            &mut ui,
            Key::Character(key.into()),
            Some(key),
            Modifiers::default(),
        );
    }
    editor.app.prepare_console(&mut ui);
    let results = editor.app.console.rows.axis.item_count();
    assert!(results > 0 && results < LOG_COUNT);
    assert!(editor.app.console.rows.pool.len() < 45);

    let errors = find_label(&ui, ui.root, "Show Errors").ok_or("LogConsole severity toggle")?;
    click(&mut editor, CONSOLE, &mut ui, errors);
    editor.app.prepare_console(&mut ui);
    assert_eq!(editor.app.console.rows.axis.item_count(), 0);
    assert!(editor.app.console.rows.pool.is_empty());
    Ok(())
}
