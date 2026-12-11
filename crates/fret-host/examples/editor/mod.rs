mod assets;
mod console;
mod diagnostics;
mod docking;
mod headless;
mod inspector;
mod lists;
mod model;
#[path = "../support/package.rs"]
mod package;
mod palette;
mod scene;
#[cfg(test)]
mod stack_gate;
mod studio;
mod vector;

use std::{
    cell::Cell,
    collections::VecDeque,
    path::PathBuf,
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use dockspace::{DragSource, DropZone, SolvedOverlay, TabKey};
use fret_base::{CONTROL_TAGS, RowKey, UiSurfaceRuntime};
use fret_core::behaviors::{KeepLifecycle, Placement};
use fret_core::layout::Length;
use fret_core::layout::ViewportMetrics;
use fret_core::paint::{PaintOverlay, PaintOverlayContext};
use fret_core::semantics::SemanticActionRequest;
use fret_core::text::{Blob, TextLayoutCache};
use fret_core::{
    ChangeSource, EditMode, EditPhase, InputDeviceId, InputEvent, InputResponse, NodeId, NodeKind,
    NodeStyle, TextureResolution, TextureResource, UiAction, UiCue, UiTree, UiValue,
};
use fret_data::frame::SurfaceFrameInput;
use fret_data::patch::{CompiledModule, MountOptions, MountedBlueprint};
use fret_data::{BlueprintError, DataStore, UiBlueprint};
use fret_dockspace::SolvedSurface;
use fret_host::session::{
    ClipboardService, HostApp, HostCommand, HostConfig, HostEvent, HostEventProxy, HostSession,
    HostedSurface, NativePopup, SharedGpuContext,
};
use fret_host::{CloseDecision, ClosePlan, CloseReason, HostWindowId, SurfaceId, SurfaceRole};
use fret_inspector::MergeMode;
use fret_inspector::TargetId;
use fret_render::{Color, DrawList, Rect, UiSurface};
use fret_wgpu::{BatchBreak, FrameStats, WgpuUiRenderer};

use assets::AssetBrowser;
use console::{Console, LOG_COUNT};
use diagnostics::Diagnostics;
use inspector::WorkbenchInspector;
use lists::Hierarchy;
use model::{Document, DocumentEdit};
use scene::{Camera, SceneGpu};
use studio::{Preview, Studio};
use vector::CanvasEditors;

pub(super) type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

#[cfg(test)]
fn with_workbench_stack(test: fn() -> Result<()>) -> Result<()> {
    // Debug builds of the nested workbench blueprints can exhaust libtest's 2 MiB stack.
    let thread = std::thread::Builder::new()
        .name("editor-workbench".into())
        .stack_size(8 * 1024 * 1024)
        .spawn(move || test().map_err(|error| error.to_string()))?;
    match thread.join() {
        Ok(result) => Ok(result?),
        Err(panic) => std::panic::resume_unwind(panic),
    }
}

const SCENE: SurfaceId = SurfaceId::ROOT;
const CONSOLE: SurfaceId = SurfaceId(2);
const OVERFLOW: SurfaceId = SurfaceId(3);
const PREVIEW: SurfaceId = SurfaceId(4);
const PRIMARY: HostWindowId = HostWindowId::PRIMARY;
const SIZE: [u32; 2] = [1280, 760];
const SCENE_TEXTURES: u32 = 1;

#[derive(Clone, Copy)]
enum HistoryDirection {
    Undo,
    Redo,
}

impl HistoryDirection {
    fn from_action(store: &DataStore, action: &UiAction) -> Option<Self> {
        let UiAction::Trigger { action, .. } = action else {
            return None;
        };
        match store.action_interner().resolve(*action)? {
            "editor.undo" => Some(Self::Undo),
            "editor.redo" => Some(Self::Redo),
            _ => None,
        }
    }
}

struct Workspace {
    mount: MountedBlueprint,
    hierarchy: Hierarchy,
    inspector: WorkbenchInspector,
    document: Document,
    selected: Vec<TargetId>,
    outliner_selection: Option<UiValue>,
    active: usize,
    undo_count: usize,
    preview_replays: VecDeque<HistoryDirection>,
    refresh_after_preview_replay: bool,
    studio: Studio,
    viewport: NodeId,
    camera: Camera,
    scene_dirty: bool,
    gpu: Option<SceneGpu>,
    diagnostics: Diagnostics,
    canvas: CanvasEditors,
    assets: AssetBrowser,
}

impl Workspace {
    fn actions(
        &mut self,
        ui: &mut HostedSurface,
        event: Option<&InputEvent>,
        response: &mut InputResponse,
        clipboard: &mut ClipboardService,
    ) -> Result<Vec<HostCommand>> {
        let mut commands = Vec::new();
        if self.sync_preview_history(ui)? {
            commands.push(HostCommand::Redraw(PREVIEW));
        }
        if let Some(event) = event {
            self.diagnostics.route_input(ui, event, response)?;
            self.assets.input(ui, event, response)?;
            self.hierarchy.input(ui, event, response);
            self.diagnostics.record_input(ui, event, response);
        }
        self.scene_dirty |= self
            .camera
            .input(&mut ui.tree, self.viewport, event, response);
        if let Some(event) = event {
            self.inspector.route_input(ui, event, response)?;
        }
        let published = ui.take_published_actions();
        for item in &published {
            self.diagnostics.record_action(&ui.store, &item.action);
        }
        let (changed, actions) = self
            .inspector
            .apply_actions(ui, &mut self.document, published)?;
        self.scene_dirty |= changed;
        for action in actions {
            self.scene_action(ui, action, clipboard, &mut commands)?;
        }
        self.sync_outliner_selection(ui)?;
        self.update_history_label(ui);
        if self.scene_dirty
            && !commands
                .iter()
                .any(|command| matches!(command, HostCommand::Redraw(SCENE)))
        {
            commands.push(HostCommand::Redraw(SCENE));
        }
        Ok(commands)
    }

    fn scene_action(
        &mut self,
        ui: &mut HostedSurface,
        action: UiAction,
        clipboard: &mut ClipboardService,
        commands: &mut Vec<HostCommand>,
    ) -> Result<()> {
        if self.diagnostics.handle_action(
            ui,
            &mut [
                &mut self.mount,
                &mut self.hierarchy.mount,
                self.inspector.skin_mount(),
            ],
            &action,
        )? {
            return Ok(());
        }
        if let Some(direction) = HistoryDirection::from_action(&ui.store, &action) {
            if self.replay(ui, direction)? {
                commands.push(HostCommand::Redraw(PREVIEW));
            }
            return Ok(());
        }
        if let Some(edit) = self.hierarchy.drop(ui, &action)? {
            self.document.history.push_with(
                "Reparent objects",
                [DocumentEdit::Reparent(edit)],
                MergeMode::Disable,
                true,
            );
            set_label(&mut ui.store, "editor.status", "Objects moved");
            return Ok(());
        }
        if palette::handle(ui, &action) {
            return Ok(());
        }
        let action = match action {
            action @ UiAction::SetPath { .. } => {
                if let Some(path) =
                    route_editor_binding(ui, action, Some(self.hierarchy.controls()))
                {
                    self.hierarchy.set_query(ui, path)?;
                    if Some(path) == ui.store.find_path("editor.palette_query") {
                        palette::refresh(ui);
                    }
                    self.update_snap(ui);
                }
                return Ok(());
            }
            action => action,
        };
        if self
            .studio
            .handle_action(ui, &action, clipboard, &self.document)?
        {
            return Ok(());
        }
        let edit_key = ui.controls.edit_key_for_action(&action);
        let UiAction::Trigger {
            action,
            payload,
            source,
            source_kind,
            ..
        } = action
        else {
            return Ok(());
        };
        let outliner_key = || RowKey::from_focus_key(payload.as_ref()?.as_str()?);
        match ui.store.action_interner().resolve(action) {
            Some("editor.outliner_commit") => {
                if let Some(fields) = payload.as_ref().and_then(UiValue::as_object)
                    && let Some(key) = fields.get("key").and_then(RowKey::from_value)
                    && let Some(label) =
                        fields.get("label").and_then(UiValue::as_str).map(str::trim)
                    && let Some(index) = lists::object_index(&key)
                    && let Some(object) = self.document.targets.objects.get_mut(index)
                    && self.hierarchy.rename(ui, &key, label)?
                {
                    object.name = label.to_owned();
                    self.refresh_inspector(ui)?;
                }
            }
            Some("editor.rename") => {
                if let Some(key) = payload.as_ref().and_then(RowKey::from_value) {
                    self.hierarchy.start_rename(ui, &key);
                }
            }
            Some("editor.delete") => self.delete(
                ui,
                payload
                    .as_ref()
                    .and_then(UiValue::as_list)
                    .unwrap_or_default(),
            )?,
            Some("editor.outliner_eye") => {
                if let Some(index) = outliner_key().as_ref().and_then(lists::object_index)
                    && self.document.toggle_visibility(index)?
                {
                    self.refresh_inspector(ui)?;
                    self.scene_dirty = true;
                }
            }
            Some("editor.outliner_lock") => {
                if let Some(key) = outliner_key() {
                    self.hierarchy.toggle_lock(&key);
                }
            }
            Some("editor.outliner_layer") => {
                if let Some(key) = outliner_key() {
                    let layer = self.hierarchy.next_layer(key);
                    set_label(
                        &mut ui.store,
                        "editor.status",
                        format!("Object moved to layer {layer}"),
                    );
                }
            }
            Some("editor.reset_camera") => {
                self.camera = Camera::default();
                self.camera.snap = self.snap(ui);
                self.scene_dirty = true;
            }
            Some("editor.toggle_snap") => {
                let value = !self.snap(ui);
                let _ = self.mount.set_local(
                    &mut ui.store,
                    self.mount.root_instance(),
                    "editor_snap",
                    value.into(),
                );
                self.update_snap(ui);
            }
            Some("editor.visual_inspector") => self.diagnostics.toggle(
                ui,
                &mut [
                    &mut self.mount,
                    &mut self.hierarchy.mount,
                    self.inspector.skin_mount(),
                ],
            )?,
            Some("editor.show_console") => commands.push(HostCommand::Show(CONSOLE)),
            Some("editor.show_preview") => {
                commands.extend([HostCommand::Show(PREVIEW), HostCommand::FloatPane(PREVIEW)]);
            }
            Some("editor.asset_zoom_in") => self.assets.zoom_by(1)?,
            Some("editor.asset_zoom_out") => self.assets.zoom_by(-1)?,
            Some("editor.select_asset") => {
                if let Some(key) = payload.as_ref().and_then(UiValue::as_u64) {
                    set_value(&mut ui.store, "editor.active_asset", key.into());
                }
            }
            Some("editor.select_assets") => {
                if let Some(keys) = payload.as_ref().and_then(UiValue::as_list) {
                    if matches!(
                        source_kind,
                        ChangeSource::Mouse
                            | ChangeSource::Touch
                            | ChangeSource::Pen
                            | ChangeSource::Ray3D
                    ) && let Some(key) = ui
                        .controls
                        .control(source)
                        .and_then(|id| ui.controls.collection(id))
                        .and_then(fret_base::Collection::highlighted_row_key)
                    {
                        self.assets.select(key, ui.tree.input_modifiers());
                        set_value(&mut ui.store, "editor.active_asset", key.to_value());
                    } else {
                        self.assets.merge_visible_selection(keys);
                    }
                    let canonical = self.assets.selection_value();
                    let path = ui.store.path("editor.grid_selection");
                    let _ = ui.store.set(path, canonical.clone());
                    if let Some(key) = edit_key
                        && let Some(revision) = ui.store.revision(path)
                    {
                        ui.controls.acknowledge_write(
                            &mut ui.tree,
                            &mut ui.store,
                            key,
                            fret_base::WriteOutcome::Accepted {
                                canonical,
                                revision,
                            },
                        );
                    }
                }
            }
            Some("editor.mark_saved") => {
                self.document.history.mark_saved();
                set_label(&mut ui.store, "editor.status", "Save point set");
            }
            Some("editor.help") => set_label(
                &mut ui.store,
                "editor.status",
                "F2 Rename  |  Shift+F10 Context menu  |  Drag assets to the Inspector",
            ),
            _ => {}
        }
        Ok(())
    }

    fn sync_outliner_selection(&mut self, ui: &mut HostedSurface) -> Result<()> {
        self.hierarchy.sync_settled_navigation(ui);
        if let Some((accepted, ids)) = self
            .hierarchy
            .selection_since(self.outliner_selection.as_ref())
        {
            self.set_selection(ui, ids.into_iter().map(|id| TargetId(id as u64)).collect())?;
            self.outliner_selection = Some(accepted);
        } else if let Some(active) = self.hierarchy.active_id(&ui.tree) {
            self.active = active;
        }
        Ok(())
    }

    fn set_selection(&mut self, ui: &mut HostedSurface, selection: Vec<TargetId>) -> Result<()> {
        if let Some(active) = self
            .hierarchy
            .active_id(&ui.tree)
            .or_else(|| selection.first().map(|id| id.0 as usize))
        {
            self.active = active;
        }
        if selection != self.selected {
            self.inspector
                .set_selection(ui, &self.document, &selection)?;
            self.selected = selection;
            set_label(
                &mut ui.store,
                "editor.selection_label",
                format!("{} selected", self.selected.len()),
            );
            self.scene_dirty = true;
        }
        Ok(())
    }

    fn replay(&mut self, ui: &mut HostedSurface, direction: HistoryDirection) -> Result<bool> {
        self.inspector.cancel_color(ui)?;
        let changed = self.document.replay(direction, |edit| {
            self.hierarchy
                .replay(ui, edit, matches!(direction, HistoryDirection::Redo))
        })?;
        if changed {
            self.refresh_inspector(ui)?;
            self.refresh_after_preview_replay = false;
            self.scene_dirty = true;
        }
        Ok(changed)
    }

    fn replay_from_preview(&mut self, direction: HistoryDirection) -> Result<bool> {
        let entry = match direction {
            HistoryDirection::Undo => self.document.history.undo_entry(),
            HistoryDirection::Redo => self.document.history.redo_entry(),
        };
        if !self.preview_replays.is_empty()
            || entry.is_some_and(|entry| {
                matches!(entry.commands.as_slice(), [DocumentEdit::Reparent(_)])
            })
        {
            self.preview_replays.push_back(direction);
            return Ok(true);
        }
        let changed = self
            .document
            .replay(direction, |_| Err("Outliner unavailable".into()))?;
        self.refresh_after_preview_replay |= changed;
        self.scene_dirty |= changed;
        Ok(changed)
    }

    fn sync_preview_history(&mut self, ui: &mut HostedSurface) -> Result<bool> {
        let mut changed = false;
        while let Some(direction) = self.preview_replays.pop_front() {
            changed |= self.replay(ui, direction)?;
        }
        if self.refresh_after_preview_replay {
            self.refresh_inspector(ui)?;
            self.refresh_after_preview_replay = false;
        }
        Ok(changed)
    }

    fn delete(&mut self, ui: &mut HostedSurface, keys: &[UiValue]) -> Result<()> {
        self.set_selection(ui, Vec::new())?;
        for key in self.hierarchy.delete(ui, keys)? {
            if let Some(index) = lists::object_index(&key)
                && let Some(object) = self.document.targets.objects.get_mut(index)
            {
                object.alive = false;
            }
        }
        self.scene_dirty = true;
        Ok(())
    }

    fn refresh_inspector(&mut self, ui: &mut HostedSurface) -> Result<()> {
        self.inspector.refresh(ui, &self.document)
    }

    fn snap(&self, ui: &HostedSurface) -> bool {
        self.mount
            .get_local(&ui.store, self.mount.root_instance(), "editor_snap")
            .and_then(UiValue::as_bool)
            .unwrap_or_default()
    }

    fn update_snap(&mut self, ui: &mut HostedSurface) {
        let snap = self.snap(ui);
        if snap != self.camera.snap {
            self.camera.snap = snap;
            self.scene_dirty = true;
            self.studio.refresh_menu_bar(ui, snap);
        }
    }

    fn update_history_label(&mut self, ui: &mut HostedSurface) {
        let count = self.document.history.undo_len();
        self.studio.update_history_availability(count);
        if self.undo_count == count {
            return;
        }
        self.undo_count = count;
        self.studio.refresh_menu_bar(ui, self.camera.snap);
        self.studio.refresh_toolbar(ui);
    }

    fn draw_scene(
        &mut self,
        ui: &mut HostedSurface,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        renderer: &mut WgpuUiRenderer,
        encoder: &mut wgpu::CommandEncoder,
    ) {
        let material = scene::register_color_material(device, renderer);
        report(self.inspector.publish_material(&mut ui.store, material));
        if self.scene_dirty {
            let scene = self
                .gpu
                .get_or_insert_with(|| SceneGpu::new(device, renderer));
            scene.draw(
                queue,
                encoder,
                &self.camera,
                &self.document.targets.objects,
                self.active,
                &self.selected,
            );
            renderer.mark_texture_updated(scene::TEXTURE);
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
    popup_fallback: Option<NodeId>,
    console_root: NodeId,
    console_glyphs: bool,
    saw_drag_preview: bool,
}

impl SmokeRun {
    fn new(mode: SmokeMode, console_root: NodeId, popup_fallback: Option<NodeId>) -> Self {
        Self {
            mode,
            step: Rc::new(Cell::new(Smoke::Scene)),
            popup_fallback,
            console_root,
            console_glyphs: false,
            saw_drag_preview: false,
        }
    }

    fn finished_drag_preview(
        &mut self,
        surface: &SolvedSurface,
        matches_drag: impl FnOnce(DragSource, &SolvedOverlay) -> bool,
    ) -> Option<bool> {
        let overlay = surface.layout().overlay.as_ref();
        if let Some(source) = surface.active_drag_source() {
            self.saw_drag_preview = overlay.is_some_and(|overlay| matches_drag(source, overlay));
            return None;
        }
        overlay
            .is_none()
            .then(|| std::mem::take(&mut self.saw_drag_preview))
    }
}

fn smoke_popup_content(tree: &mut UiTree) -> NodeId {
    tree.spawn(
        NodeKind::Box,
        NodeStyle::default().with(|style| {
            style.width = Length::Px(920.0);
            style.height = Length::Px(72.0);
            style.background = Color::from_srgb8(40, 82, 100, 255);
        }),
    )
}

struct Editor {
    workspace: Workspace,
    console: Console,
    console_mount: MountedBlueprint,
    preview: Preview,
    paint_surface: SurfaceId,
    parked_console: Option<Box<HostedSurface>>,
    parked_preview: Option<Box<HostedSurface>>,
    console_floating: bool,
    preview_floating: bool,
    dock_items: Option<docking::PaneItems>,
    proxy: Option<HostEventProxy>,
    smoke: Option<SmokeRun>,
    popup_in_owner: bool,
    frame_started: Option<Instant>,
    frames: u64,
}

type EditorBundle<T> = (
    Box<T>,
    Box<HostedSurface>,
    Box<HostedSurface>,
    Box<HostedSurface>,
);

impl Editor {
    fn new(text: &mut TextLayoutCache) -> Result<EditorBundle<Self>> {
        let EditorSources {
            workbench: blueprint,
            outliner,
            inspector,
            preview,
        } = load_editor_sources()?;
        let document = Document::default();
        let selected = vec![TargetId(0)];
        let mut store = DataStore::new();
        let command_icons = Studio::seed(&mut store, &blueprint)?;
        palette::seed(&mut store);
        AssetBrowser::seed(&mut store);
        set_value(&mut store, "editor.devtools_open", false.into());
        set_label(&mut store, "editor.selection_label", "1 selected");
        let (mut primary, mut mount) =
            mount_surface(blueprint.clone(), "EditorWorkspace", store, text)?;
        let viewport = find(&primary, "viewport")?;
        primary.tree.set_texture_resource(
            viewport,
            TextureResource {
                resolution: Some(TextureResolution::Ready(scene::TEXTURE)),
                ..Default::default()
            },
        )?;
        primary
            .tree
            .node_mut(viewport)?
            .set_viewport_content_size(Some(scene::EXTENT.map(|n| n as f32)))?;
        let outliner_parent = find(&primary, "outliner_mount")?;
        let hierarchy = Hierarchy::mount(
            &mut primary,
            outliner_parent,
            outliner,
            &document.targets.objects,
        )?;
        let fields = find(&primary, "inspector_fields")?;
        let inspector =
            WorkbenchInspector::new(&mut primary, fields, inspector, &document, &selected)?;
        let studio = Studio::new(&mut primary, &document, command_icons)?;
        palette::register(&mut primary);
        let diagnostics = Diagnostics::new(find(&primary, "devtools_mount")?);
        let canvas = CanvasEditors::new(
            find(&primary, "curve-plot")?,
            find(&primary, "gradient-ramp")?,
        );
        let assets = AssetBrowser::new(
            find(&primary, "assets-scroll")?,
            find(&primary, "assets-listbox")?,
            primary.root,
        )?;
        primary.flush_with_mount_deltas(text, [&mut mount], |_, _, _, _| {})?;
        primary.layout(screen(SIZE), text);
        let workspace = Workspace {
            mount,
            hierarchy,
            inspector,
            document,
            selected,
            outliner_selection: None,
            active: 0,
            undo_count: 0,
            preview_replays: VecDeque::new(),
            refresh_after_preview_replay: false,
            studio,
            viewport,
            camera: Camera::default(),
            scene_dirty: true,
            gpu: None,
            diagnostics,
            canvas,
            assets,
        };

        let mut store = DataStore::new();
        Console::seed(&mut store);
        set_label(&mut store, "editor.log_count", "100000 entries");
        set_label(&mut store, "editor.row_mode", "Uniform rows");
        set_label(&mut store, "editor.window_action", "Float Pane");
        let (mut console_ui, console_mount) =
            mount_surface(blueprint.clone(), "EditorConsole", store, text)?;
        let console = Console::new(
            &console_ui,
            &console_mount,
            find(&console_ui, "console_list")?,
        )?;
        console_ui.layout(screen(SIZE), text);
        let (preview, mut preview_ui) = Preview::new(
            blueprint,
            preview,
            &workspace.studio.catalog,
            &workspace.document,
            text,
        )?;
        set_label(
            &mut preview_ui.store,
            "editor.preview_window_action",
            "Float Pane",
        );

        let mut editor = Box::new(Self {
            workspace,
            console,
            console_mount,
            preview,
            paint_surface: SCENE,
            parked_console: None,
            parked_preview: None,
            console_floating: false,
            preview_floating: false,
            dock_items: None,
            proxy: None,
            smoke: None,
            popup_in_owner: false,
            frame_started: None,
            frames: 0,
        });
        let input = frame_input(primary.root, SIZE);
        editor.prepare_scene(&mut primary, input, text)?;
        primary.step_with_app(SCENE, input, text, editor.as_mut())?;
        editor.prepare_console(&mut console_ui)?;
        let input = frame_input(console_ui.root, SIZE);
        console_ui.step_with_app(CONSOLE, input, text, editor.as_mut())?;
        Ok((editor, primary, console_ui, preview_ui))
    }

    fn console_actions(
        &mut self,
        ui: &mut HostedSurface,
        event: Option<&InputEvent>,
        response: &mut InputResponse,
        commands: &mut Vec<HostCommand>,
    ) -> Result<()> {
        self.console.input(ui, event, response);
        for published in ui.take_published_actions() {
            let action = published.action;
            let name = match &action {
                UiAction::Trigger { action, .. } => ui.store.action_interner().resolve(*action),
                _ => None,
            };
            match name {
                Some("editor.window") => {
                    commands.push(toggle_floating(CONSOLE, self.console_floating))
                }
                Some("editor.latest") => self.console.latest(),
                Some("editor.append") => self.console.append(ui),
                Some("editor.row_mode") => self.console.toggle_mode(ui),
                Some("editor.clear_log") => self.console.clear(ui),
                _ => {
                    route_editor_binding(ui, action, None);
                }
            }
        }
        self.console.sync(ui)?;
        Ok(())
    }

    fn prepare_scene(
        &mut self,
        ui: &mut HostedSurface,
        input: SurfaceFrameInput,
        text: &mut TextLayoutCache,
    ) -> Result<()> {
        self.workspace.update_snap(ui);
        self.workspace.update_history_label(ui);
        if ui.tree.bounds(ui.root).is_none_or(|bounds| {
            (bounds.width, bounds.height) != input.render_surface().logical_size()
        }) {
            ui.layout_with_app(SCENE, input, text, self);
        }
        let elapsed = Duration::from_secs_f32(input.delta_seconds.max(0.0));
        self.workspace.hierarchy.prepare(ui, elapsed)?;
        Ok(())
    }

    fn prepare_console(&mut self, ui: &mut HostedSurface) -> Result<()> {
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
            floating_action_label(self.console_floating),
        );
        self.console.sync(ui)
    }

    fn prepare_preview(&mut self, ui: &mut HostedSurface) -> Result<()> {
        set_label(
            &mut ui.store,
            "editor.preview_window_action",
            floating_action_label(self.preview_floating),
        );
        self.preview
            .prepare(ui, &self.workspace.studio.catalog, &self.workspace.document)
    }

    fn close_decision(&self, panes: &[SurfaceId], reason: CloseReason) -> CloseDecision {
        let dirty = self.workspace.document.history.is_dirty();
        let closes_document = panes.iter().any(|id| matches!(*id, SCENE | PREVIEW));
        if reason != CloseReason::SessionExit && panes.contains(&SCENE) {
            eprintln!("editor: the Scene pane stays open while the editor is running");
            CloseDecision::Cancel
        } else if dirty && (reason == CloseReason::SessionExit || closes_document) {
            eprintln!("editor: close canceled; use File > Set save point first");
            CloseDecision::Cancel
        } else {
            CloseDecision::Allow
        }
    }

    fn smoke_frame(
        &mut self,
        surface: &SolvedSurface,
        items: docking::PaneItems,
        commands: &mut Vec<HostCommand>,
    ) {
        let Some(smoke) = &mut self.smoke else {
            return;
        };
        let floating = docking::presented_floating(surface, items.console);
        let console_ok = self.console.count == LOG_COUNT + 1
            && !self.console.rows.window.is_empty()
            && smoke.console_glyphs;
        let next = match smoke.step.get() {
            Smoke::Scene if docking::presented_floating(surface, items.scene) == Some(false) => {
                commands.push(HostCommand::Show(CONSOLE));
                Smoke::Docked
            }
            Smoke::Docked if floating == Some(false) && console_ok => {
                let offset = (self.console.rows.limit() - 1_400.0).max(0.0);
                self.console.rows.offset = offset;
                if smoke.mode == SmokeMode::Drag {
                    println!(
                        "Hold Alt (Option on macOS), drag the Console tab into the editor, and release before letting go of Alt."
                    );
                    commands.push(HostCommand::Redraw(CONSOLE));
                } else {
                    commands.push(HostCommand::FloatPane(CONSOLE));
                }
                Smoke::Floating { offset }
            }
            Smoke::Docked if floating == Some(false) => Smoke::Failed,
            Smoke::Floating { offset } => {
                let dragged = smoke.mode == SmokeMode::Drag;
                let Some(previewed) = smoke.finished_drag_preview(surface, |source, overlay| {
                    matches!(source, DragSource::Tab { key, .. } if key == TabKey::Item(items.console))
                        && overlay.floating_preview.is_some()
                }) else {
                    return;
                };
                if floating != Some(true) {
                    return;
                }
                if (dragged && !previewed) || !console_ok || self.console.rows.offset != offset {
                    Smoke::Failed
                } else if let Some(fallback_root) = smoke.popup_fallback {
                    commands.push(HostCommand::OpenPopup(NativePopup {
                        owner: PRIMARY,
                        surface: OVERFLOW,
                        anchor: self.console.rows.panel,
                        placement: Placement::default(),
                        working_area: None,
                        fallback_root,
                    }));
                    Smoke::OpeningPopup { offset }
                } else {
                    println!(
                        "Drag the Console tab from inside the floating frame over the Scene pane, then release on its center docking guide."
                    );
                    Smoke::Returning { offset }
                }
            }
            Smoke::OpeningPopup { offset } if floating == Some(true) && self.popup_in_owner => {
                commands.extend(close_popup_and_dock());
                Smoke::Returning { offset }
            }
            Smoke::Returning { offset } => {
                let Some(previewed) = smoke.finished_drag_preview(surface, |source, overlay| {
                    let is_console =
                        matches!(
                            source,
                            DragSource::Tab { key, .. } if key == TabKey::Item(items.console)
                        ) || matches!(source, DragSource::Floating(_) | DragSource::Pane(_));
                    let merges = overlay.tab_gap.is_some()
                        || overlay.guide_clusters.iter().any(|cluster| {
                            cluster
                                .buttons
                                .iter()
                                .any(|button| button.active && button.zone == DropZone::Center)
                        });
                    is_console && merges && overlay.drop_preview.is_some()
                }) else {
                    return;
                };
                if floating != Some(false) {
                    return;
                }
                if (smoke.mode == SmokeMode::Commands || previewed)
                    && docking::shares_tab_group(surface, items.scene, items.console)
                    && console_ok
                    && self.console.rows.offset == offset
                    && !self.popup_in_owner
                {
                    Smoke::Complete
                } else {
                    Smoke::Failed
                }
            }
            _ => return,
        };
        if matches!(next, Smoke::Complete | Smoke::Failed) {
            commands.push(HostCommand::Exit);
        }
        println!("editor smoke: committed dock frame -> {next:?}");
        smoke.step.set(next);
    }
}

impl HostApp for Editor {
    fn frame_mounts(&mut self, id: SurfaceId) -> impl Iterator<Item = &mut MountedBlueprint> {
        match id {
            SCENE => [
                Some(&mut self.workspace.mount),
                Some(&mut self.workspace.hierarchy.mount),
                Some(self.workspace.inspector.skin_mount()),
            ],
            CONSOLE => [Some(&mut self.console_mount), None, None],
            PREVIEW => {
                let [mount, skin] = self.preview.mounts();
                [Some(mount), Some(skin), None]
            }
            _ => [None, None, None],
        }
        .into_iter()
        .flatten()
    }

    fn flush_surface_mounts(
        &mut self,
        id: SurfaceId,
        runtime: &mut UiSurfaceRuntime<'_>,
    ) -> std::result::Result<(), BlueprintError> {
        match id {
            SCENE => {
                let Workspace {
                    mount,
                    hierarchy,
                    inspector,
                    diagnostics,
                    assets,
                    document,
                    ..
                } = &mut self.workspace;
                report(assets.sync(
                    runtime.frame.tree,
                    runtime.frame.store,
                    runtime.controls,
                    mount,
                ));
                trace_repaint(runtime.frame.tree, mount.root(), "assets");
                inspector.capture_color_text_commits(runtime.frame.tree, runtime.frame.store);
                runtime.flush_with_controller_mount(
                    [&mut *mount, inspector.skin_mount()],
                    hierarchy.controller_mount(),
                )?;
                trace_repaint(runtime.frame.tree, mount.root(), "publish");
                report(hierarchy.project(runtime.frame.tree, &document.targets.objects));
                trace_repaint(runtime.frame.tree, mount.root(), "outliner");
                inspector.retire_closed_color(runtime.frame.tree, runtime.frame.store);
                report(diagnostics.sync(
                    runtime.frame.tree,
                    runtime.frame.store,
                    &mut [mount, &mut hierarchy.mount, inspector.skin_mount()],
                ));
                Ok(())
            }
            _ => runtime.flush(self.frame_mounts(id)),
        }
    }

    fn paint_overlay(&mut self, id: SurfaceId) -> Option<&mut dyn PaintOverlay> {
        self.paint_surface = id;
        Some(self)
    }

    fn ready(&mut self, proxy: HostEventProxy) {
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
        input: SurfaceFrameInput,
        text: &mut TextLayoutCache,
    ) -> fret_host::FrameRequests {
        let mut siblings = Vec::new();
        match id {
            SCENE => {
                self.frame_started = Some(Instant::now());
                if report(self.workspace.sync_preview_history(ui)).unwrap_or_default() {
                    siblings.push(PREVIEW);
                }
                report(self.prepare_scene(ui, input, text));
                self.workspace
                    .draw_scene(ui, &gpu.device, &gpu.queue, &mut gpu.renderer, encoder);
            }
            CONSOLE => {
                report(self.prepare_console(ui));
                self.popup_in_owner = self
                    .smoke
                    .as_ref()
                    .and_then(|smoke| smoke.popup_fallback)
                    .is_some_and(|root| ui.tree.layer_surface(root) == Some(ui.root));
            }
            PREVIEW => {
                report(self.prepare_preview(ui));
            }
            _ => {}
        }
        fret_host::FrameRequests {
            siblings,
            ..Default::default()
        }
    }

    fn intercept_input(
        &mut self,
        id: SurfaceId,
        ui: &mut HostedSurface,
        event: &InputEvent,
    ) -> bool {
        self.intercept_input_for_device(id, ui, InputDeviceId::DEFAULT, event)
    }

    fn intercept_input_for_device(
        &mut self,
        id: SurfaceId,
        ui: &mut HostedSurface,
        device: InputDeviceId,
        event: &InputEvent,
    ) -> bool {
        if id != SCENE {
            return false;
        }
        if report(self.workspace.diagnostics.pick_input(
            ui,
            &mut [
                &mut self.workspace.mount,
                &mut self.workspace.hierarchy.mount,
                self.workspace.inspector.skin_mount(),
            ],
            device,
            event,
        ))
        .unwrap_or(false)
        {
            return true;
        }
        if let Some(target) = self
            .workspace
            .canvas
            .input(&mut ui.tree, ui.root, device, event)
        {
            self.workspace.diagnostics.record_input(
                ui,
                event,
                &InputResponse {
                    consumed: true,
                    target: Some(target),
                    ..Default::default()
                },
            );
            return true;
        }
        if let Some(response) = self.workspace.inspector.pre_dispatch(ui, event) {
            self.workspace
                .diagnostics
                .record_input(ui, event, &response);
            return true;
        }
        self.workspace.hierarchy.before_input(ui, event);
        false
    }

    fn handle_semantic_action(
        &mut self,
        id: SurfaceId,
        ui: &mut HostedSurface,
        request: SemanticActionRequest,
    ) -> bool {
        if id == PREVIEW {
            return self
                .preview
                .semantic(ui, &self.workspace.studio.catalog, request);
        }
        if id != SCENE {
            return false;
        }
        if self.workspace.inspector.semantic(ui, request) {
            return true;
        }
        let Some(selection) = self.workspace.hierarchy.semantic(ui, request) else {
            return false;
        };
        report(
            self.workspace.set_selection(
                ui,
                selection
                    .into_iter()
                    .map(|id| TargetId(id as u64))
                    .collect(),
            ),
        );
        true
    }

    fn on_actions(
        &mut self,
        id: SurfaceId,
        ui: &mut HostedSurface,
        event: Option<&InputEvent>,
        response: &mut InputResponse,
        clipboard: &mut ClipboardService,
        _text: &mut TextLayoutCache,
    ) -> Vec<HostCommand> {
        let mut commands = Vec::new();
        match id {
            SCENE => {
                return report(self.workspace.actions(ui, event, response, clipboard))
                    .unwrap_or_default();
            }
            PREVIEW => {
                report(
                    self.preview
                        .route_input(ui, &self.workspace.studio.catalog, response),
                );
                let mut forwarded = Vec::new();
                for published in ui.take_published_actions() {
                    if matches!(&published.action, UiAction::Trigger { action, .. } if ui.store.action_interner().resolve(*action) == Some("editor.preview_window"))
                    {
                        commands.push(toggle_floating(PREVIEW, self.preview_floating));
                    } else {
                        forwarded.push(published);
                    }
                }
                let result = self
                    .preview
                    .actions(
                        ui,
                        &self.workspace.studio.catalog,
                        &mut self.workspace.document,
                        forwarded,
                    )
                    .and_then(|(mut changed, replays)| {
                        for direction in replays {
                            changed |= self.workspace.replay_from_preview(direction)?;
                        }
                        self.prepare_preview(ui)?;
                        Ok(changed)
                    });
                if report(result).unwrap_or_default() {
                    commands.push(HostCommand::Redraw(SCENE));
                }
            }
            CONSOLE => {
                report(self.console_actions(ui, event, response, &mut commands));
            }
            _ => {}
        }
        commands
    }

    fn on_cues(&mut self, id: SurfaceId, cues: &[UiCue]) {
        if id == SCENE {
            self.workspace.diagnostics.record_cues(cues);
        }
    }

    fn wants_batch_trace(&self, surface: SurfaceId) -> bool {
        surface == SCENE && self.workspace.diagnostics.tools.wants_batch_trace()
    }

    fn batch_trace(&mut self, surface: SurfaceId, trace: &mut dyn Iterator<Item = BatchBreak>) {
        if surface == SCENE {
            self.workspace.diagnostics.record_batches(trace);
        }
    }

    fn presented(
        &mut self,
        surface: SurfaceId,
        window: HostWindowId,
        stats: FrameStats,
    ) -> Vec<HostCommand> {
        if surface == SCENE
            && let Some(started) = self.frame_started.take()
        {
            self.frames += 1;
            if let Some(history) = self.workspace.diagnostics.tools.perf_tap() {
                use fret_devtools::{FrameTiming, StageTiming, TimingStage};
                history.record(FrameTiming {
                    frame: self.frames,
                    stages: [(
                        TimingStage::Present,
                        StageTiming {
                            cpu: Some(started.elapsed()),
                            gpu: None,
                        },
                    )]
                    .into(),
                });
            }
        }
        if surface == SCENE
            && window == PRIMARY
            && let Some(smoke) = &self.smoke
            && matches!(smoke.step.get(), Smoke::Scene | Smoke::Docked)
            && (stats.external_textures != SCENE_TEXTURES || stats.glyph_instances == 0)
        {
            smoke.step.set(Smoke::Failed);
            return vec![HostCommand::Exit];
        }
        if surface == OVERFLOW
            && window != PRIMARY
            && stats.draw_calls > 0
            && let Some(smoke) = &self.smoke
            && let Smoke::OpeningPopup { offset } = smoke.step.get()
        {
            smoke.step.set(Smoke::Returning { offset });
            return close_popup_and_dock().into();
        }
        Vec::new()
    }

    fn dock_presented(&mut self, window: HostWindowId, surface: &SolvedSurface) {
        if window != PRIMARY || surface.surface() != docking::SURFACE {
            return;
        }
        let Some(items) = self.dock_items else {
            return;
        };
        let mut commands = Vec::new();
        for (pane, item, previous) in [
            (CONSOLE, items.console, &mut self.console_floating),
            (PREVIEW, items.preview, &mut self.preview_floating),
        ] {
            if let Some(floating) = docking::presented_floating(surface, item)
                && std::mem::replace(previous, floating) != floating
            {
                commands.push(HostCommand::Redraw(pane));
            }
        }
        self.smoke_frame(surface, items, &mut commands);
        if !commands.is_empty()
            && let Some(proxy) = &self.proxy
        {
            let _ = proxy.send_event(HostEvent::Commands(commands));
        }
    }

    fn pane_title(&self, id: SurfaceId) -> Option<&str> {
        docking::pane_title(id, self.workspace.document.history.is_dirty())
    }

    fn surface_role(&self, id: SurfaceId) -> SurfaceRole {
        if id == SCENE {
            SurfaceRole::Document
        } else {
            SurfaceRole::Utility
        }
    }

    fn on_surface_destroyed(&mut self, id: SurfaceId, ui: &mut HostedSurface) {
        let retained = match id {
            CONSOLE => &mut self.parked_console,
            PREVIEW => &mut self.parked_preview,
            _ => return,
        };
        let mut tree = UiTree::new();
        let root = tree.spawn(NodeKind::Box, NodeStyle::default());
        let placeholder = HostedSurface::new(tree, DataStore::new(), Default::default(), root);
        *retained = Some(Box::new(std::mem::replace(ui, placeholder)));
    }

    fn restore_tab(&mut self, id: SurfaceId) -> Option<HostedSurface> {
        match id {
            CONSOLE => self.parked_console.take().map(|surface| *surface),
            PREVIEW => self.parked_preview.take().map(|surface| *surface),
            OVERFLOW
                if self
                    .smoke
                    .as_ref()
                    .is_some_and(|smoke| smoke.mode == SmokeMode::Commands) =>
            {
                let mut tree = UiTree::new();
                let root = smoke_popup_content(&mut tree);
                Some(HostedSurface::new(
                    tree,
                    DataStore::new(),
                    Default::default(),
                    root,
                ))
            }
            _ => None,
        }
    }

    fn on_close(&mut self, plan: &ClosePlan, reason: CloseReason) -> CloseDecision {
        self.close_decision(plan.surfaces(), reason)
    }
}

impl PaintOverlay for Editor {
    fn bounds(&self, node: NodeId, bounds: Rect) -> Option<Rect> {
        if self.paint_surface == CONSOLE
            && self
                .smoke
                .as_ref()
                .is_some_and(|smoke| node == smoke.console_root)
        {
            return Some(bounds);
        }
        if self.paint_surface == SCENE {
            let workspace = &self.workspace;
            for painter in [
                &workspace.hierarchy.paint as &dyn PaintOverlay,
                &workspace.canvas,
                &workspace.assets,
                &workspace.diagnostics,
            ] {
                if let Some(bounds) = painter.bounds(node, bounds) {
                    return Some(bounds);
                }
            }
        }
        None
    }

    fn paint(&mut self, tree: &UiTree, context: PaintOverlayContext, out: &mut DrawList) {
        if self.paint_surface == CONSOLE
            && let Some(smoke) = &mut self.smoke
            && context.node == smoke.console_root
        {
            // The root overlay runs after its descendants, with only Console's draw list.
            smoke.console_glyphs = !out.glyphs().is_empty();
        }
        if self.paint_surface == SCENE {
            let workspace = &mut self.workspace;
            for painter in [
                &mut workspace.hierarchy.paint as &mut dyn PaintOverlay,
                &mut workspace.canvas,
                &mut workspace.assets,
                &mut workspace.diagnostics,
            ] {
                if painter.bounds(context.node, context.bounds).is_some() {
                    painter.paint(tree, context, out);
                }
            }
        }
    }
}

fn trace_repaint(tree: &UiTree, root: NodeId, stage: &str) {
    if std::env::var_os("FRET_AUDIT_TRACE").is_some() {
        let dirty = tree.dirty_nodes();
        let samples: Vec<_> = dirty.iter().rev().take(8).map(|&node| (node, tree.key(node))).collect();
        eprintln!("{stage}: {} nodes, visuals={}, {samples:?}", dirty.len(), tree.has_dirty_surface_visuals(root));
    }
}

fn report<T, E: std::fmt::Display>(result: std::result::Result<T, E>) -> Option<T> {
    result.map_err(|error| eprintln!("editor: {error}")).ok()
}

fn route_editor_binding(
    ui: &mut HostedSurface,
    action: UiAction,
    extra_controls: Option<&mut fret_base::BaseRuntime>,
) -> Option<fret_data::PathId> {
    let UiAction::SetPath {
        path,
        phase: EditPhase::Commit,
        ref mode,
        channel: None,
        ..
    } = action
    else {
        return None;
    };
    let value = match mode {
        EditMode::Absolute(value) => value.clone(),
        EditMode::RelativeDelta(_) | EditMode::ScaleRatio(_) => {
            mode.apply_to(ui.store.public_value(path)?)?
        }
    };
    let _ = ui.store.set(path, value.clone());
    if let Some(revision) = ui.store.revision(path)
        && ui.store.public_value(path) == Some(&value)
    {
        for controls in std::iter::once(&mut ui.controls).chain(extra_controls) {
            if let Some(key) = controls.edit_key_for_action(&action) {
                controls.acknowledge_write(
                    &mut ui.tree,
                    &mut ui.store,
                    key,
                    fret_base::WriteOutcome::Accepted {
                        canonical: value,
                        revision,
                    },
                );
                break;
            }
        }
    }
    Some(path)
}

const STUDIO_REGISTRY: &[(&str, &str)] = &[("studio", "fret-ui-studio")];
const EDITOR_REGISTRIES: &[(&str, &str)] = &[
    ("app", "fret-ui-app"),
    ("studio", "fret-ui-studio"),
    ("icons", "fret-ui-icons"),
];
fn compile_editor(source: &str) -> Result<UiBlueprint> {
    compile_workbench_package("editor.fret", &[("editor.fret", source)], STUDIO_REGISTRY)
}

fn compile_workbench_package(
    entry: &str,
    modules: &[(&str, &str)],
    registries: &[(&str, &str)],
) -> Result<UiBlueprint> {
    package::compile_with_sources(entry, modules, registries, |files| {
        for (path, bytes) in files {
            if path == "registries/fret-ui-studio/src/themes/dark.fret" {
                // Keep workbench captions on the font's natural line grid so the
                // retained layout and the rounded text geometry have the same extent.
                *bytes = std::str::from_utf8(bytes)?
                    .replace("line_height: RatioScale = 1.4x", "line_height: RatioScale = 1.0x")
                    .into_bytes();
            }
        }
        Ok(())
    })
}

struct EditorSources {
    workbench: UiBlueprint,
    outliner: Arc<CompiledModule>,
    inspector: UiBlueprint,
    preview: UiBlueprint,
}

fn load_editor_sources() -> Result<EditorSources> {
    let dir = std::env::var_os("FRET_EXAMPLES_DIR")
        .map_or_else(|| package::repository().join("examples"), PathBuf::from);
    let path = dir.join("editor.fret");
    let source = std::fs::read_to_string(&path)
        .map_err(|error| format!("could not read {}: {error}", path.display()))?;
    Ok(EditorSources {
        workbench: compile_editor(&source)?,
        outliner: compile_workbench_package(
            "outliner.fret",
            &[("outliner.fret", include_str!("outliner.fret"))],
            EDITOR_REGISTRIES,
        )?
        .compile(CONTROL_TAGS)?,
        inspector: compile_workbench_package(
            "workbench_inspector.fret",
            &[
                (
                    "workbench_inspector.fret",
                    include_str!("workbench_inspector.fret"),
                ),
                ("inspector_color.fret", include_str!("inspector_color.fret")),
            ],
            EDITOR_REGISTRIES,
        )?,
        preview: compile_workbench_package(
            "preview_inspector.fret",
            &[(
                "preview_inspector.fret",
                include_str!("preview_inspector.fret"),
            )],
            EDITOR_REGISTRIES,
        )?,
    })
}

fn editor_fonts(interactive: bool) -> TextLayoutCache {
    #[cfg(feature = "system-fonts")]
    let mut text = if interactive {
        TextLayoutCache::with_system_fonts()
    } else {
        TextLayoutCache::new()
    };
    #[cfg(not(feature = "system-fonts"))]
    let mut text = {
        let _ = interactive;
        TextLayoutCache::new()
    };
    text.register_font_blob(Blob::new(Arc::new(ttf_noto_sans::REGULAR)));
    text
}

fn mount_surface(
    blueprint: UiBlueprint,
    template: &str,
    mut store: DataStore,
    text: &mut TextLayoutCache,
) -> Result<(Box<HostedSurface>, MountedBlueprint)> {
    let mut tree = UiTree::new();
    let tags = [CONTROL_TAGS, &[fret_grid::DATA_GRID_TAG]].concat();
    let mut mount = blueprint.compile(&tags)?.mount(
        &mut tree,
        &mut store,
        template,
        MountOptions {
            track_changes: true,
            ..Default::default()
        },
    )?;
    let mut ui = Box::new(HostedSurface::new(
        tree,
        store,
        Default::default(),
        mount.root(),
    ));
    ui.controls.attach(&mut ui.tree, &mut ui.store, &mount)?;
    ui.flush_with_mount_deltas(text, [&mut mount], |_, _, _, _| {})?;
    Ok((ui, mount))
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

fn set_value(store: &mut DataStore, name: &str, value: UiValue) {
    let path = store.path(name);
    let _ = store.set(path, value);
}

fn get_str<'a>(store: &'a DataStore, name: &str) -> Option<&'a str> {
    store.get(store.find_path(name)?)?.as_str()
}

fn set_label(store: &mut DataStore, name: &str, text: impl AsRef<str>) {
    let path = store.path(name);
    let text = text.as_ref();
    if store.get(path).and_then(UiValue::as_str) != Some(text) {
        let _ = store.set(path, UiValue::Str(text.into()));
    }
}

fn output_color(mount: &MountedBlueprint, name: &str) -> Result<Color> {
    let [red, green, blue, alpha] = mount
        .output(name)
        .and_then(UiValue::as_vec4)
        .ok_or_else(|| format!("editor blueprint is missing color `{name}`"))?;
    if alpha == 0.0 {
        Ok(Color::TRANSPARENT)
    } else {
        Ok(Color::from_linear(
            red / alpha,
            green / alpha,
            blue / alpha,
            alpha,
        ))
    }
}

fn screen([width, height]: [u32; 2]) -> UiSurface {
    UiSurface::ScreenOverlay {
        width: width as f32,
        height: height as f32,
        scale_factor: 1.0,
    }
}

fn frame_input(root: NodeId, size: [u32; 2]) -> SurfaceFrameInput {
    let surface = screen(size);
    SurfaceFrameInput::new(
        root,
        ViewportMetrics::new(surface.logical_size().into()),
        1.0,
        0.0,
    )
    .for_surface(surface)
}

fn config(title: &str, [width, height]: [u32; 2]) -> HostConfig {
    HostConfig::new(title.to_owned(), width, height)
}

fn toggle_floating(id: SurfaceId, floating: bool) -> HostCommand {
    if floating {
        HostCommand::DockPane(id)
    } else {
        HostCommand::FloatPane(id)
    }
}

fn floating_action_label(floating: bool) -> &'static str {
    if floating { "Dock Back" } else { "Float Pane" }
}

fn close_popup_and_dock() -> [HostCommand; 2] {
    [
        HostCommand::ClosePopup(OVERFLOW),
        HostCommand::DockPane(CONSOLE),
    ]
}

pub(super) fn run() -> Result<()> {
    const USAGE: &str = "usage: editor [--restore-workspace <path> | --smoke | --smoke-drag | --headless [--enforce-budget] [--dump-dir <dir>] [--capture-reel <dir>]]";
    let mut mode = None;
    let mut headless = false;
    let mut enforce = false;
    let mut dump_dir = None;
    let mut reel_dir = None;
    let mut workspace = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--smoke" if mode.is_none() && !headless => mode = Some(SmokeMode::Commands),
            "--smoke-drag" if mode.is_none() && !headless => mode = Some(SmokeMode::Drag),
            "--headless" if mode.is_none() => headless = true,
            "--enforce-budget" if mode.is_none() => enforce = true,
            "--dump-dir" if mode.is_none() => {
                let path = args.next().ok_or("--dump-dir requires a path")?;
                dump_dir = Some(PathBuf::from(path));
                headless = true;
            }
            "--capture-reel" if mode.is_none() => {
                let path = args.next().ok_or("--capture-reel requires a path")?;
                reel_dir = Some(PathBuf::from(path));
                headless = true;
            }
            "--restore-workspace" if workspace.is_none() => {
                workspace = Some(PathBuf::from(
                    args.next().ok_or("--restore-workspace requires a path")?,
                ));
            }
            _ => return Err(USAGE.into()),
        }
    }
    if (enforce && !headless) || (workspace.is_some() && (headless || mode.is_some())) {
        return Err(USAGE.into());
    }
    if let Some(dir) = reel_dir {
        return headless::capture_reel(&dir);
    }
    if headless {
        return headless::run(enforce, dump_dir);
    }
    let mut text = editor_fonts(true);
    let (mut editor, primary, mut console, preview) = Editor::new(&mut text)?;
    let popup_fallback =
        (mode == Some(SmokeMode::Commands)).then(|| smoke_popup_content(&mut console.tree));
    let console_root = console.root;
    let mut host = HostSession::new(config("Fret Editor", SIZE), *primary);
    *host.text_cache_mut() = text;
    if !host.add_tab(CONSOLE, *console, KeepLifecycle::Keep) {
        return Err("could not register the Console tab".into());
    }
    if !host.add_tab(PREVIEW, *preview, KeepLifecycle::Keep) {
        return Err("could not register the Preview tab".into());
    }
    let snapshot = workspace.map(std::fs::read).transpose()?;
    editor.dock_items = Some(docking::install_workspace(&mut host, snapshot.as_deref())?);
    let smoke = mode.map(|mode| SmokeRun::new(mode, console_root, popup_fallback));
    editor.smoke = smoke.clone();
    host.run(*editor)?;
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
