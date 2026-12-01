mod headless;
mod lists;
mod model;
mod scene;
#[cfg(feature = "vello")]
mod vector;

use std::{
    cell::Cell,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use fret_core::behaviors::{KeepLifecycle, Placement};
use fret_core::input::{KeyBinding, KeyChord, KeyCode, KeyStroke, Modifiers};
use fret_core::layout::Length;
use fret_core::text::{Blob, GenericFamily};
use fret_core::{
    ActionId, EditPhase, InputEvent, InputResponse, NodeId, NodeKind, NodeStyle, PointerId,
    UiAction, UiTree, UiValue,
};
use fret_data::patch::{MountedBlueprint, mount_blueprint};
use fret_data::{DataStore, UiBlueprint, UiReflect, parse_blueprint};
use fret_host::dock::{CloseDecision, ClosePlan, HostWindowId, SurfaceId};
use fret_host::session::{
    HostApp, HostCommand, HostConfig, HostEvent, HostSession, HostedSurface, NativePopup,
    RedrawPolicy, SharedGpuContext,
};
#[cfg(feature = "vello")]
use fret_host::session::{HostError, VectorFrame};
use fret_render::{Color, UiSurface};
use fret_wgpu::{BatchBreak, FrameStats, WgpuUiRenderer};
use fret_widgets::BuiltInspector;
use fret_widgets::devtools::{VisualAction, VisualBatchTrace, VisualInspector};
use fret_widgets::primitives::Widgets;
use fret_widgets::property_inspector::InspectorAction;
use winit::event_loop::EventLoopProxy;

use lists::{Console, Hierarchy, LOG_COUNT};
use model::{GROUP_SIZE, GROUPS, SceneObject, Undo};
use scene::{Camera, SceneGpu};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const SCENE: SurfaceId = SurfaceId(1);
const CONSOLE: SurfaceId = SurfaceId(2);
const OVERFLOW: SurfaceId = SurfaceId(3);
const PRIMARY: HostWindowId = HostWindowId(1);
const SIZE: [u32; 2] = [1280, 760];
const FLOAT_SIZE: [u32; 2] = [880, 540];
const SCENE_TEXTURES: u32 = if cfg!(feature = "vello") { 3 } else { 1 };

struct Workspace {
    mount: MountedBlueprint,
    hierarchy: Hierarchy,
    inspector: BuiltInspector,
    objects: Vec<SceneObject>,
    selected: usize,
    undo: Vec<Undo>,
    undo_action: ActionId,
    viewport: NodeId,
    camera: Camera,
    scene_dirty: bool,
    gpu: Option<SceneGpu>,
    visual: Option<VisualInspector>,
    visual_trace_presented: bool,
    #[cfg(feature = "vello")]
    curves: vector::CurveOverlay,
}

impl Workspace {
    fn actions(
        &mut self,
        ui: &mut HostedSurface,
        event: Option<&InputEvent>,
        response: &mut InputResponse,
    ) -> Vec<HostCommand> {
        self.scene_dirty |= self
            .camera
            .input(&mut ui.tree, self.viewport, event, response);
        let selection = self
            .hierarchy
            .input(ui, event, response)
            .filter(|&id| id != self.selected);
        let undo_scrub = ui.tree.pointer_capture(PointerId::Mouse).is_some_and(|capture| capture.pointer_lock)
            && ui.tree.pending_actions().iter().any(|action| {
                matches!(action, UiAction::Trigger { action, .. } if *action == self.undo_action)
            });
        if selection.is_some() || undo_scrub {
            ui.widgets.suspend(&mut ui.tree, self.inspector.root);
        }
        let mut actions = Vec::new();
        self.inspector.drain_actions(
            &mut ui.tree,
            &mut ui.store,
            &mut ui.widgets,
            &mut self.objects[self.selected],
            response,
            |action| actions.push(action),
        );
        let mut commands = Vec::new();
        let undo_size = self.undo.len();
        for action in actions {
            match action {
                InspectorAction::Forward(ref action) if self.visual_action(ui, action) => {}
                InspectorAction::Applied {
                    action:
                        UiAction::SetPath {
                            path,
                            mode: fret_core::EditMode::Absolute(value),
                            phase,
                            ..
                        },
                    before,
                } => {
                    self.scene_dirty |= phase != EditPhase::Begin;
                    // The Inspector supplies the original value across all Live updates.
                    if phase == EditPhase::Commit && before != value {
                        self.undo.push(Undo {
                            object: self.selected,
                            path,
                            before,
                        });
                    }
                }
                InspectorAction::Forward(UiAction::Trigger { action, .. })
                    if action == self.undo_action =>
                {
                    self.undo(ui);
                }
                InspectorAction::Forward(action @ UiAction::Trigger { action: id, .. }) => {
                    if ui.store.action_interner().resolve(id) == Some("editor.show_console") {
                        commands.push(HostCommand::Show(CONSOLE));
                    } else {
                        ui.tree.emit_action(action);
                    }
                }
                InspectorAction::Forward(action) => ui.tree.emit_action(action),
                _ => {}
            }
        }
        if undo_size != self.undo.len() {
            let label = if self.undo.is_empty() {
                "Undo".to_owned()
            } else {
                format!("Undo ({})", self.undo.len())
            };
            set_label(&mut ui.store, "editor.undo_label", label);
        }
        if let Some(selected) = selection {
            self.hierarchy.select(ui, self.selected, selected);
            self.selected = selected;
            self.refresh_inspector(ui);
            self.scene_dirty = true;
        }
        commands
    }

    fn visual_action(&mut self, ui: &mut HostedSurface, action: &UiAction) -> bool {
        let toggle = matches!(action, UiAction::Trigger { action, .. }
            if ui.store.action_interner().resolve(*action) == Some("editor.visual_inspector"));
        if toggle && self.visual.is_none() {
            match VisualInspector::mount(&mut ui.tree, ui.root, &mut ui.store) {
                Ok(panel) => {
                    ui.tree.set_observer(Some(panel.observer()));
                    self.visual = Some(panel);
                }
                Err(error) => eprintln!("Visual Inspector: {error}"),
            }
            return true;
        }
        let Some(panel) = &mut self.visual else {
            return false;
        };
        let response = if toggle {
            VisualAction::Close
        } else {
            match panel.handle_action(&mut ui.tree, &mut ui.store, &mut [&mut self.mount], action) {
                Ok(response) => response,
                Err(error) => {
                    eprintln!("Visual Inspector: {error}");
                    return false;
                }
            }
        };
        if response == VisualAction::Close
            && let Some(panel) = self.visual.take()
        {
            ui.tree.set_observer(None);
            if let Err(error) = panel.close(
                &mut ui.tree,
                &mut ui.store,
                &mut [&mut self.mount],
                &mut ui.text,
            ) {
                eprintln!("Visual Inspector: {error}");
            }
        }
        response != VisualAction::Forward
    }

    fn undo(&mut self, ui: &mut HostedSurface) {
        if let Some(Undo {
            object,
            path,
            before,
        }) = self.undo.pop()
            && let Some(field) = ui.store.resolve_path(path)
            && self.objects[object].set_field(field, before)
        {
            if object == self.selected {
                self.refresh_inspector(ui);
            }
            self.scene_dirty = true;
        }
    }

    fn refresh_inspector(&self, ui: &mut HostedSurface) {
        self.inspector.refresh(
            &mut ui.tree,
            &mut ui.store,
            &mut ui.widgets,
            &self.objects[self.selected],
        );
    }

    fn prepare(&mut self, ui: &mut HostedSurface, screen: UiSurface) -> bool {
        self.hierarchy.sync(ui, &self.objects, self.selected);
        self.visual.as_mut().is_some_and(|panel| {
            ui.layout(screen);
            panel.set_stats(
                &mut ui.store,
                panel.frame_stats(),
                ui.frame_stats.batch_breaks,
            );
            panel
                .sync(&mut ui.tree, &mut ui.store)
                .expect("embedded inspector bindings")
        })
    }

    fn draw_scene(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        renderer: &mut WgpuUiRenderer,
        encoder: &mut wgpu::CommandEncoder,
    ) {
        if self.scene_dirty {
            let scene = self
                .gpu
                .get_or_insert_with(|| SceneGpu::new(device, renderer));
            scene.draw(queue, encoder, &self.camera, &self.objects, self.selected);
            self.scene_dirty = false;
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Smoke {
    Scene,
    Docked,
    Floating { offset: f64 },
    OpeningPopup { offset: f64 },
    Returning { offset: f64 },
    Complete,
    Failed,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SmokeMode {
    Commands,
    Drag,
}

#[derive(Clone)]
struct SmokeRun {
    mode: SmokeMode,
    step: Rc<Cell<Smoke>>,
    popup_closed: Rc<Cell<bool>>,
}

struct Editor {
    workspace: Workspace,
    console: Console,
    console_mount: MountedBlueprint,
    console_window: HostWindowId,
    proxy: Option<EventLoopProxy<HostEvent>>,
    smoke: Option<SmokeRun>,
}

impl Editor {
    fn new() -> Result<(Self, HostedSurface, HostedSurface)> {
        let blueprint = load_blueprint()?;
        let font = Blob::new(Arc::new(ttf_noto_sans::REGULAR));

        let mut store = DataStore::new();
        let texture = store.path("editor.scene_texture");
        let _ = store.set(texture, UiValue::Texture(scene::TEXTURE));
        let vectors_enabled = store.path("editor.vectors_enabled");
        let _ = store.set(vectors_enabled, UiValue::Bool(cfg!(feature = "vello")));
        #[cfg(feature = "vello")]
        for (path, id) in [
            ("editor.curve_grid", vector::GRID),
            ("editor.curve_trace", vector::TRACE),
        ] {
            let path = store.path(path);
            let _ = store.set(path, UiValue::Texture(id));
        }
        set_label(&mut store, "editor.undo_label", "Undo");
        let (mut primary, mount) =
            mount_surface(blueprint.clone(), "EditorWorkspace", store, font.clone())?;
        let viewport = find(&primary, "viewport")?;
        primary
            .tree
            .node_mut(viewport)
            .and_then(|mut node| {
                node.set_viewport_content_size(Some(scene::EXTENT.map(|n| n as f32)))
            })
            .unwrap_or_default();
        let hierarchy = Hierarchy::new(&primary, &mount, find(&primary, "hierarchy_list")?)?;
        let objects: Vec<_> = (0..GROUPS * GROUP_SIZE).map(SceneObject::new).collect();
        let inspector = BuiltInspector::from_reflect(
            &mut primary.tree,
            &mut primary.store,
            &mut primary.widgets,
            &objects[0],
        )?;
        let fields = find(&primary, "inspector_fields")?;
        primary.tree.append_child(fields, inspector.root)?;
        style_inspector(&mut primary, &inspector, mount.namespace());
        let undo_action = primary.store.action_interner_mut().intern("editor.undo");
        primary.tree.keymap_mut().bind(KeyBinding {
            args: None,
            chord: KeyChord::single(KeyStroke::logical(
                KeyCode::Character("z".into()),
                Modifiers::PRIMARY,
            )),
            context: None,
            action: undo_action,
            layer: 0,
            allow_in_text_input: false,
            repeat: false,
        });
        let workspace = Workspace {
            mount,
            hierarchy,
            inspector,
            objects,
            selected: 0,
            undo: Vec::new(),
            undo_action,
            viewport,
            camera: Camera::default(),
            scene_dirty: true,
            gpu: None,
            visual: None,
            visual_trace_presented: false,
            #[cfg(feature = "vello")]
            curves: vector::CurveOverlay::new([
                find(&primary, "curve_grid")?,
                find(&primary, "curve_trace")?,
            ]),
        };

        let mut store = DataStore::new();
        set_label(&mut store, "editor.log_count", "100000 entries");
        set_label(&mut store, "editor.row_mode", "Uniform rows");
        set_label(&mut store, "editor.window_action", "Tear Out");
        let (mut console_ui, console_mount) =
            mount_surface(blueprint, "EditorConsole", store, font)?;
        let dock_grip = find(&console_ui, "console_window")?;
        console_ui.set_dock_drag_handle(dock_grip, CONSOLE);
        let console = Console::new(
            &console_ui,
            &console_mount,
            find(&console_ui, "console_list")?,
        )?;
        primary.store.flush(&mut primary.tree);
        primary.layout(screen(SIZE));
        console_ui.layout(screen(SIZE));

        Ok((
            Self {
                workspace,
                console,
                console_mount,
                console_window: PRIMARY,
                proxy: None,
                smoke: None,
            },
            primary,
            console_ui,
        ))
    }

    fn console_actions(
        &mut self,
        ui: &mut HostedSurface,
        event: Option<&InputEvent>,
        response: &mut InputResponse,
    ) -> Vec<HostCommand> {
        self.console.input(ui, event, response);
        let actions: Vec<_> = ui.tree.drain_actions().collect();
        let mut commands = Vec::new();
        for action in actions {
            let name = match &action {
                UiAction::Trigger { action, .. } => ui.store.action_interner().resolve(*action),
                _ => None,
            };
            match name {
                Some("editor.window") => {
                    if self.console_window == PRIMARY {
                        commands.push(tear_out());
                    } else if !self.drag_smoke() {
                        commands.push(dock_back());
                    }
                }
                Some("editor.show_scene") => commands.push(HostCommand::Show(SCENE)),
                Some("editor.latest") => self.console.latest(),
                Some("editor.append") => self.console.append(ui),
                Some("editor.row_mode") => self.console.toggle_mode(ui),
                _ => ui.tree.emit_action(action),
            }
        }
        commands
    }

    fn prepare_console(&mut self, ui: &mut HostedSurface) {
        if self
            .smoke
            .as_ref()
            .is_some_and(|smoke| smoke.step.get() == Smoke::Docked)
            && self.console.count == LOG_COUNT
        {
            self.console.append(ui);
        }
        set_label(
            &mut ui.store,
            "editor.window_action",
            if self.console_window == PRIMARY {
                "Tear Out"
            } else {
                "Dock Back"
            },
        );
        self.console.sync(ui);
    }

    fn drag_smoke(&self) -> bool {
        self.smoke
            .as_ref()
            .is_some_and(|smoke| smoke.mode == SmokeMode::Drag)
    }

    fn verify_presentation(
        &mut self,
        surface: SurfaceId,
        window: HostWindowId,
        stats: FrameStats,
    ) -> Option<HostCommand> {
        let smoke = self.smoke.as_ref()?;
        let console_ok = self.console.count == LOG_COUNT + 1 && !self.console.rows.pool.is_empty();
        let (next, command) = match (smoke.step.get(), surface, window) {
            (Smoke::Scene, SCENE, PRIMARY)
                if stats.external_textures == SCENE_TEXTURES && stats.glyph_instances > 0 =>
            {
                (Smoke::Docked, Some(HostCommand::Show(CONSOLE)))
            }
            (Smoke::Docked, CONSOLE, PRIMARY) if console_ok && stats.glyph_instances > 0 => {
                let offset = (self.console.rows.limit() - 1_400.0).max(0.0);
                self.console.rows.offset = offset;
                (Smoke::Floating { offset }, Some(tear_out()))
            }
            (Smoke::Floating { offset }, CONSOLE, window)
                if window != PRIMARY
                    && console_ok
                    && self.console.rows.offset == offset
                    && stats.glyph_instances > 0 =>
            {
                if smoke.mode == SmokeMode::Commands {
                    (
                        Smoke::OpeningPopup { offset },
                        Some(HostCommand::OpenPopup(NativePopup {
                            owner: window,
                            surface: OVERFLOW,
                            anchor: self.console.rows.panel,
                            placement: Placement::default(),
                            working_area: None,
                        })),
                    )
                } else {
                    (Smoke::Returning { offset }, None)
                }
            }
            (Smoke::OpeningPopup { offset }, OVERFLOW, window)
                if window != PRIMARY && window != self.console_window && stats.draw_calls > 0 =>
            {
                (Smoke::Returning { offset }, Some(dock_back()))
            }
            (Smoke::Returning { offset }, CONSOLE, PRIMARY)
                if console_ok
                    && self.console.rows.offset == offset
                    && stats.glyph_instances > 0
                    && (smoke.mode == SmokeMode::Drag || smoke.popup_closed.get()) =>
            {
                (Smoke::Complete, Some(HostCommand::Exit))
            }
            (Smoke::Scene, SCENE, PRIMARY)
            | (Smoke::Docked | Smoke::Returning { .. }, CONSOLE, PRIMARY) => {
                (Smoke::Failed, Some(HostCommand::Exit))
            }
            (Smoke::Floating { .. }, CONSOLE, window) if window != PRIMARY => {
                (Smoke::Failed, Some(HostCommand::Exit))
            }
            _ => return None,
        };
        println!(
            "editor smoke: presented surface {} in window {} -> {next:?}",
            surface.0, window.0
        );
        if smoke.mode == SmokeMode::Drag && matches!(next, Smoke::Returning { .. }) {
            println!("Drag Dock Back from the floating console into the main editor and release.");
        }
        smoke.step.set(next);
        command
    }
}

impl HostApp for Editor {
    fn frame_mounts(&mut self, id: SurfaceId) -> impl Iterator<Item = &mut MountedBlueprint> {
        match id {
            SCENE => Some(&mut self.workspace.mount),
            CONSOLE => Some(&mut self.console_mount),
            _ => None,
        }
        .into_iter()
    }

    fn ready(&mut self, proxy: EventLoopProxy<HostEvent>) {
        self.proxy = Some(proxy.clone());
        if let Some(smoke) = &self.smoke {
            let seconds = if smoke.mode == SmokeMode::Drag {
                90
            } else {
                20
            };
            std::thread::spawn(move || {
                std::thread::sleep(Duration::from_secs(seconds));
                let _ = proxy.send_event(HostEvent::Commands(vec![HostCommand::Exit]));
            });
        }
    }

    fn on_gpu_recovered(&mut self, _gpu: &mut SharedGpuContext) {
        self.workspace.gpu = None;
        self.workspace.scene_dirty = true;
    }

    fn before_frame(
        &mut self,
        id: SurfaceId,
        ui: &mut HostedSurface,
        gpu: &mut SharedGpuContext,
        encoder: &mut wgpu::CommandEncoder,
        screen: UiSurface,
        _dt: f32,
    ) -> fret_host::FrameRequests {
        if id == SCENE {
            let redraw = self.workspace.prepare(ui, screen);
            self.workspace
                .draw_scene(&gpu.device, &gpu.queue, &mut gpu.renderer, encoder);
            return fret_host::FrameRequests {
                redraw: if redraw {
                    RedrawPolicy::Continuous
                } else {
                    RedrawPolicy::OnDemand
                },
                ..Default::default()
            };
        } else if id == CONSOLE {
            self.prepare_console(ui);
        }
        fret_host::FrameRequests::default()
    }

    #[cfg(feature = "vello")]
    fn vector_frame(
        &mut self,
        id: SurfaceId,
        ui: &mut HostedSurface,
        frame: VectorFrame<'_, '_>,
    ) -> std::result::Result<(), HostError> {
        if id == SCENE {
            let size = self.workspace.objects[self.workspace.selected].size;
            self.workspace.curves.record(frame, &mut ui.tree, size)?;
        }
        Ok(())
    }

    fn intercept_input(
        &mut self,
        id: SurfaceId,
        ui: &mut HostedSurface,
        event: &InputEvent,
    ) -> bool {
        id == SCENE
            && self.workspace.visual.as_mut().is_some_and(|panel| {
                panel
                    .pick_input(
                        &mut ui.tree,
                        &mut ui.store,
                        &mut [&mut self.workspace.mount],
                        ui.root,
                        event,
                    )
                    .unwrap_or_else(|error| {
                        eprintln!("Visual Inspector: {error}");
                        false
                    })
            })
    }

    fn on_actions(
        &mut self,
        id: SurfaceId,
        ui: &mut HostedSurface,
        event: Option<&InputEvent>,
        response: &mut InputResponse,
        _clipboard: &mut fret_host::ClipboardService,
    ) -> Vec<HostCommand> {
        match id {
            SCENE => self.workspace.actions(ui, event, response),
            CONSOLE => self.console_actions(ui, event, response),
            OVERFLOW => {
                if let Some(smoke) = &self.smoke
                    && event.is_none()
                    && smoke.mode == SmokeMode::Commands
                    && matches!(smoke.step.get(), Smoke::Returning { .. })
                {
                    smoke.popup_closed.set(true);
                }
                Vec::new()
            }
            _ => Vec::new(),
        }
    }

    fn wants_batch_trace(&self, surface: SurfaceId) -> bool {
        surface == SCENE
            && self
                .workspace
                .visual
                .as_ref()
                .is_some_and(VisualInspector::wants_batch_trace)
    }

    fn batch_trace(&mut self, surface: SurfaceId, trace: &mut dyn Iterator<Item = BatchBreak>) {
        if surface == SCENE
            && let Some(panel) = &mut self.workspace.visual
        {
            panel.set_batch_trace(trace.map(|batch| VisualBatchTrace {
                rect: batch.bounds,
                instance_start: batch.instance_start,
                reason: batch.reason,
            }));
            self.workspace.visual_trace_presented = true;
        }
    }

    fn presented(
        &mut self,
        surface: SurfaceId,
        window: HostWindowId,
        stats: FrameStats,
    ) -> Vec<HostCommand> {
        let update_button = surface == CONSOLE && self.console_window != window;
        if surface == CONSOLE {
            self.console_window = window;
        }
        self.verify_presentation(surface, window, stats)
            .or_else(|| {
                (surface == SCENE && std::mem::take(&mut self.workspace.visual_trace_presented))
                    .then_some(HostCommand::Redraw(SCENE))
            })
            .or_else(|| update_button.then_some(HostCommand::Redraw(CONSOLE)))
            .into_iter()
            .collect()
    }

    fn on_close(&mut self, plan: &ClosePlan, reason: fret_host::CloseReason) -> CloseDecision {
        if reason == fret_host::CloseReason::Window
            && plan.window() != PRIMARY
            && plan.surfaces() == [CONSOLE]
        {
            if self.drag_smoke() {
                return CloseDecision::Cancel;
            }
            if let Some(proxy) = &self.proxy
                && proxy
                    .send_event(HostEvent::Commands(vec![dock_back()]))
                    .is_ok()
            {
                // The host settles this close before the queued Dock moves its surface back.
                return CloseDecision::Cancel;
            }
        }
        CloseDecision::Allow
    }
}

fn load_blueprint() -> Result<UiBlueprint> {
    let dir = std::env::var_os("FRET_EXAMPLES_DIR").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples"),
        PathBuf::from,
    );
    let path = dir.join("editor.fret");
    let source = std::fs::read_to_string(&path)
        .map_err(|error| format!("could not read {}: {error}", path.display()))?;
    parse_blueprint(&source)
        .map_err(|error| format!("could not parse {}: {error}", path.display()).into())
}

fn mount_surface(
    blueprint: UiBlueprint,
    template: &str,
    mut store: DataStore,
    font: Blob<u8>,
) -> Result<(HostedSurface, MountedBlueprint)> {
    let mut tree = UiTree::new();
    let mount = mount_blueprint(&mut tree, &mut store, blueprint, template, None)?;
    let mut ui = HostedSurface::new(tree, store, Widgets::default(), mount.root());
    let fonts = ui.text.font_collection_mut();
    let families = fonts.register_fonts(font, None);
    fonts.set_generic_families(
        GenericFamily::SansSerif,
        families.into_iter().map(|(id, _)| id),
    );
    Ok((ui, mount))
}

fn style_inspector(
    ui: &mut HostedSurface,
    inspector: &BuiltInspector,
    namespace: &fret_data::MountId,
) {
    let paths = fret_widgets::WidgetThemePaths::canonical(&mut ui.store, Some(namespace));
    ui.widgets
        .bind_theme(&ui.tree, &mut ui.store, inspector.root, paths);
    let tree = &mut ui.tree;
    let _ = tree
        .node_mut(inspector.root)
        .is_ok_and(|mut node| node.apply_property("gap", &UiValue::F64(8.0)));
    for category in ["Transform", "Rendering"] {
        let (header, content) = inspector
            .category_nodes(category)
            .expect("reflected category");
        let _ = tree
            .node_mut(header)
            .is_ok_and(|mut node| node.apply_property("padding", &UiValue::F64(6.0)));
        let _ = tree
            .node_mut(content)
            .is_ok_and(|mut node| node.apply_property("gap", &UiValue::F64(3.0)));
    }
    for (field, row) in &inspector.field_nodes {
        let _ = tree
            .node_mut(*row)
            .is_ok_and(|mut node| node.apply_property("height", &UiValue::F64(30.0)));
        let _ = tree
            .node_mut(*row)
            .is_ok_and(|mut node| node.apply_property("padding-start", &UiValue::F64(7.0)));
        let _ = tree.node_mut(*row).is_ok_and(|mut node| {
            node.apply_property("align-items", &UiValue::Str("center".into()))
        });
        let _ = tree.node_mut(*row).is_ok_and(|mut node| {
            node.apply_property("justify-content", &UiValue::Str("space-between".into()))
        });
        if let Some(path) = ui.store.find_path(field) {
            for &editor in inspector.editor_nodes(path) {
                let _ = tree
                    .node_mut(editor)
                    .is_ok_and(|mut node| node.apply_property("padding", &UiValue::F64(5.0)));
            }
        }
    }
}

fn find(ui: &HostedSurface, key: &str) -> Result<NodeId> {
    let mut nodes = vec![ui.root];
    while let Some(node) = nodes.pop() {
        if ui.tree.key(node) == Some(key) {
            return Ok(node);
        }
        nodes.extend_from_slice(ui.tree.children(node));
    }
    Err(format!("editor blueprint is missing `{key}`").into())
}

fn set_label(store: &mut DataStore, name: &str, text: impl AsRef<str>) {
    let path = store.path(name);
    let text = text.as_ref();
    if store.get(path).and_then(UiValue::as_str) != Some(text) {
        let _ = store.set(path, UiValue::Str(text.into()));
    }
}

fn token_color(store: &DataStore, mount: &MountedBlueprint, name: &str) -> Result<Color> {
    let path = mount.namespace().qualify(name);
    match store.find_path(&path).and_then(|path| store.get(path)) {
        Some(UiValue::Color(color)) => Ok(*color),
        _ => Err(format!("editor blueprint is missing color token `{path}`").into()),
    }
}

fn screen([width, height]: [u32; 2]) -> UiSurface {
    UiSurface::ScreenOverlay {
        width: width as f32,
        height: height as f32,
        scale_factor: 1.0,
    }
}

fn config(title: &str, [width, height]: [u32; 2]) -> HostConfig {
    HostConfig::new(title.to_owned(), width, height)
}

fn tear_out() -> HostCommand {
    HostCommand::TearOut {
        surface: CONSOLE,
        config: config("Fret Editor · Log Console", FLOAT_SIZE),
    }
}

fn dock_back() -> HostCommand {
    HostCommand::Dock {
        surface: CONSOLE,
        window: PRIMARY,
        placement: Default::default(),
    }
}

pub(super) fn run() -> Result<()> {
    let mut args = std::env::args().skip(1);
    let (mode, headless) = match (args.next().as_deref(), args.next()) {
        (None, None) => (None, false),
        (Some("--smoke"), None) => (Some(SmokeMode::Commands), false),
        (Some("--smoke-drag"), None) => (Some(SmokeMode::Drag), false),
        (Some("--headless"), None) => (None, true),
        _ => return Err("usage: editor [--smoke | --smoke-drag | --headless]".into()),
    };
    let (mut editor, primary, console) = Editor::new()?;
    if headless {
        return headless::run(editor, primary, console);
    }
    let mut host = HostSession::new(config("Fret Editor", SIZE), primary);
    if !host.add_tab(CONSOLE, console, KeepLifecycle::Keep) {
        return Err("could not register the Console tab".into());
    }
    if mode == Some(SmokeMode::Commands) {
        let mut tree = UiTree::new();
        let root = tree.spawn(
            NodeKind::Box,
            NodeStyle::default().with(|style| {
                style.width = Length::Px(920.0);
                style.height = Length::Px(72.0);
                style.background = Color::from_srgb8(40, 82, 100, 255);
            }),
        );
        let popup = HostedSurface::new(tree, DataStore::new(), Widgets::default(), root);
        if !host.add_tab(OVERFLOW, popup, KeepLifecycle::Destroy) {
            return Err("could not register the native smoke popup".into());
        }
    }
    let smoke = mode.map(|mode| SmokeRun {
        mode,
        step: Rc::new(Cell::new(Smoke::Scene)),
        popup_closed: Rc::new(Cell::new(false)),
    });
    editor.smoke = smoke.clone();
    host.run(editor)?;
    if let Some(smoke) = smoke {
        let step = smoke.step.get();
        if step != Smoke::Complete {
            return Err(format!("native editor smoke stopped at {step:?}").into());
        }
        println!(
            "{}",
            match smoke.mode {
                SmokeMode::Commands => "EDITOR_NATIVE_SMOKE_OK",
                SmokeMode::Drag => "EDITOR_NATIVE_DRAG_SMOKE_OK",
            }
        );
    }
    Ok(())
}
