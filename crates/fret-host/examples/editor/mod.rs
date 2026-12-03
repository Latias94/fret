mod assets;
mod console;
mod diagnostics;
mod docking;
mod headless;
mod inspector;
mod lists;
mod model;
mod palette;
mod scene;
mod studio;
mod vector;

use std::{
    cell::Cell,
    collections::VecDeque,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::{Duration, Instant},
};

use fret_base::{CONTROL_TAGS, UiSurfaceRuntime};
use fret_core::behaviors::{KeepLifecycle, Placement};
use fret_core::layout::Length;
use fret_core::layout::ViewportMetrics;
use fret_core::paint::{PaintOverlay, PaintOverlayContext};
use fret_core::semantics::SemanticActionRequest;
use fret_core::text::{Blob, TextLayoutCache};
use fret_core::{
    EditMode, EditPhase, InputEvent, InputResponse, NodeId, NodeKind, NodeStyle, UiAction, UiCue,
    UiTree, UiValue,
};
use fret_data::asset::{
    AssetBytes, AssetUri, CompositeAssetProvider, LoadOutcome, MemoryAssetProvider, load_blueprint,
};
use fret_data::frame::SurfaceFrameInput;
use fret_data::patch::{CompiledModule, MountOptions, MountedBlueprint};
use fret_data::{BlueprintError, DataStore, UiBlueprint};
use fret_host::dock::{CloseDecision, ClosePlan, HostWindowId, SurfaceId, WorkspaceLayout};
use fret_host::session::{
    ClipboardService, HostApp, HostCommand, HostConfig, HostEvent, HostSession, HostedSurface,
    NativePopup, SharedGpuContext,
};
use fret_inspector::MergeMode;
use fret_inspector::TargetId;
use fret_render::{Color, DrawList, Rect, UiSurface};
use fret_ui_assets::BuiltinAssetProvider;
use fret_wgpu::{BatchBreak, FrameStats, WgpuUiRenderer};
use winit::event_loop::EventLoopProxy;

use assets::AssetBrowser;
use console::{Console, LOG_COUNT};
use diagnostics::Diagnostics;
use docking::DockChrome;
use inspector::WorkbenchInspector;
use lists::Hierarchy;
use model::{Document, DocumentEdit};
use scene::{Camera, SceneGpu};
use studio::{Preview, Studio};
use vector::CanvasEditors;

pub(super) type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const SCENE: SurfaceId = SurfaceId::ROOT;
const CONSOLE: SurfaceId = SurfaceId(2);
const OVERFLOW: SurfaceId = SurfaceId(3);
const PREVIEW: SurfaceId = SurfaceId(4);
const PRIMARY: HostWindowId = HostWindowId::PRIMARY;
const SIZE: [u32; 2] = [1280, 760];
const FLOAT_SIZE: [u32; 2] = [880, 540];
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
        dock: &DockChrome,
        mut commands: Vec<HostCommand>,
    ) -> Result<Vec<HostCommand>> {
        if self.sync_preview_history(ui)? {
            commands.push(HostCommand::Redraw(PREVIEW));
        }
        if let Some(event) = event {
            self.assets.input(ui, event, response)?;
            if let Some(selection) = self.hierarchy.input(ui, event, response) {
                self.set_selection(
                    ui,
                    selection
                        .into_iter()
                        .map(|id| TargetId(id as u64))
                        .collect(),
                )?;
            }
            self.diagnostics.record_input(ui, event, response);
        }
        self.scene_dirty |= self
            .camera
            .input(&mut ui.tree, self.viewport, event, response);
        if let Some(event) = event {
            self.inspector.route_input(ui, event, response)?;
        }
        loop {
            for action in ui.tree.pending_actions() {
                self.diagnostics.record_action(&ui.store, action);
            }
            let (changed, actions) = self.inspector.drain_actions(ui, &mut self.document)?;
            self.scene_dirty |= changed;
            if actions.is_empty() {
                break;
            }
            for action in actions {
                if let Some(command) = dock.handle_action(ui, &action, SCENE) {
                    commands.push(command);
                    continue;
                }
                self.scene_action(ui, action, clipboard, &mut commands)?;
            }
        }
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
                if let Some(path) = route_editor_binding(ui, action) {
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
        let UiAction::Trigger {
            action, payload, ..
        } = action
        else {
            return Ok(());
        };
        let key = payload.as_ref().and_then(UiValue::as_str);
        match ui.store.action_interner().resolve(action) {
            Some("editor.outliner_commit") => {
                if let Some(fields) = payload.as_ref().and_then(UiValue::as_object)
                    && let Some(key) = fields.get("key").and_then(UiValue::as_str)
                    && let Some(label) =
                        fields.get("label").and_then(UiValue::as_str).map(str::trim)
                    && let Ok(index) = key.parse::<usize>()
                    && let Some(object) = self.document.targets.objects.get_mut(index)
                    && self.hierarchy.rename(ui, key, label)?
                {
                    object.name = label.to_owned();
                    self.refresh_inspector(ui)?;
                }
            }
            Some("editor.rename") => {
                if let Some(key) = key {
                    self.hierarchy.start_rename(ui, key);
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
                if let Some(index) = key.and_then(|key| key.parse().ok())
                    && self.document.toggle_visibility(index)?
                {
                    self.refresh_inspector(ui)?;
                    self.scene_dirty = true;
                }
            }
            Some("editor.outliner_lock") => {
                if let Some(key) = key {
                    self.hierarchy.toggle_lock(key);
                }
            }
            Some("editor.outliner_layer") => {
                if let Some(key) = key {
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
            Some("editor.show_preview") => commands.push(docking::tear_out(PREVIEW)),
            Some("editor.asset_zoom_in") => self.assets.zoom_by(1)?,
            Some("editor.asset_zoom_out") => self.assets.zoom_by(-1)?,
            Some("editor.select_asset") => {
                if let Some(key) = key {
                    self.assets.select(key, ui.tree.input_modifiers());
                    set_label(&mut ui.store, "editor.active_asset", key);
                }
            }
            Some("editor.mark_saved") => {
                self.document.history.mark_saved();
                set_label(&mut ui.store, "editor.status", "Save point set");
            }
            Some("editor.help") => set_label(
                &mut ui.store,
                "editor.status",
                "F2 Rename  ·  Shift+F10 Context menu  ·  Drag assets to the Inspector",
            ),
            _ => {}
        }
        Ok(())
    }

    fn set_selection(&mut self, ui: &mut HostedSurface, selection: Vec<TargetId>) -> Result<()> {
        if let Some(active) = self
            .hierarchy
            .active_key(&ui.tree)
            .and_then(|key| key.parse().ok())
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
            if let Ok(index) = key.parse::<usize>()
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
        set_value(
            &mut ui.store,
            "editor.sv_material",
            UiValue::I64(i64::from(material.0)),
        );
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
    popup_fallback: Option<NodeId>,
    popup_in_owner: Cell<bool>,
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
    dock: DockChrome,
    paint_surface: SurfaceId,
    parked_console: Option<HostedSurface>,
    parked_preview: Option<HostedSurface>,
    console_window: HostWindowId,
    preview_window: HostWindowId,
    proxy: Option<EventLoopProxy<HostEvent>>,
    smoke: Option<SmokeRun>,
    frame_started: Option<Instant>,
    frames: u64,
}

impl Editor {
    fn new(
        text: &mut TextLayoutCache,
    ) -> Result<(Self, HostedSurface, HostedSurface, HostedSurface)> {
        let (blueprint, outliner, inspector_skin) = load_editor_sources()?;
        let document = Document::default();
        let selected = vec![TargetId(0)];
        let mut store = DataStore::new();
        Studio::seed(&mut store);
        palette::seed(&mut store);
        AssetBrowser::seed(&mut store);
        DockChrome::seed(&mut store, SCENE);
        set_label(&mut store, "editor.selection_label", "1 selected");
        set_value(
            &mut store,
            "editor.scene_texture",
            UiValue::Texture(scene::TEXTURE),
        );
        let (mut primary, mut mount) =
            mount_surface(blueprint.clone(), "EditorWorkspace", store, text)?;
        let viewport = find(&primary, "viewport")?;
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
        let inspector = WorkbenchInspector::new(
            &mut primary,
            fields,
            inspector_skin.clone(),
            &document,
            &selected,
        )?;
        let studio = Studio::new(&mut primary, &document)?;
        palette::register(&mut primary);
        let diagnostics = Diagnostics::new(find(&primary, "devtools_mount")?)?;
        let canvas = CanvasEditors::new(
            find(&primary, "curve-plot")?,
            find(&primary, "gradient-ramp")?,
        );
        let assets = AssetBrowser::new(find(&primary, "assets-scroll")?)?;
        primary.flush_with_mount_deltas(text, [&mut mount], |_, _, _, _| {})?;
        primary.layout(screen(SIZE), text);
        let workspace = Workspace {
            mount,
            hierarchy,
            inspector,
            document,
            selected,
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
        DockChrome::seed(&mut store, CONSOLE);
        set_label(&mut store, "editor.log_count", "100000 entries");
        set_label(&mut store, "editor.row_mode", "Uniform rows");
        set_label(&mut store, "editor.window_action", "Tear Out");
        let (mut console_ui, console_mount) =
            mount_surface(blueprint.clone(), "EditorConsole", store, text)?;
        let console = Console::new(
            &console_ui,
            &console_mount,
            find(&console_ui, "console_list")?,
            blueprint.clone().compile(CONTROL_TAGS)?,
            "studio::LogRow",
        )?;
        console_ui.layout(screen(SIZE), text);
        let (preview, preview_ui) = Preview::new(
            blueprint,
            inspector_skin,
            &workspace.studio.catalog,
            &workspace.document,
            text,
        )?;

        let mut editor = Self {
            workspace,
            console,
            console_mount,
            preview,
            dock: DockChrome::default(),
            paint_surface: SCENE,
            parked_console: None,
            parked_preview: None,
            console_window: PRIMARY,
            preview_window: PRIMARY,
            proxy: None,
            smoke: None,
            frame_started: None,
            frames: 0,
        };
        let input = frame_input(primary.root, SIZE);
        editor.prepare_scene(&mut primary, input, text)?;
        primary.step_with_app(SCENE, input, text, &mut editor)?;
        editor.prepare_console(&mut console_ui)?;
        let input = frame_input(console_ui.root, SIZE);
        console_ui.step_with_app(CONSOLE, input, text, &mut editor)?;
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
        let actions: Vec<_> = ui.tree.drain_actions().collect();
        for action in actions {
            if let Some(command) = self.dock.handle_action(ui, &action, CONSOLE) {
                commands.push(command);
                continue;
            }
            let name = match &action {
                UiAction::Trigger { action, .. } => ui.store.action_interner().resolve(*action),
                _ => None,
            };
            match name {
                Some("editor.window") if self.console_window == PRIMARY => {
                    commands.push(tear_out())
                }
                Some("editor.window") if !self.drag_smoke() => commands.push(dock_back()),
                Some("editor.latest") => self.console.latest(),
                Some("editor.append") => self.console.append(ui),
                Some("editor.row_mode") => self.console.toggle_mode(ui),
                Some("editor.clear_log") => self.console.clear(ui),
                _ => {
                    route_editor_binding(ui, action);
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
        self.dock.prepare(
            ui,
            &self.workspace.mount,
            SCENE,
            self.workspace.document.history.is_dirty(),
        );
        if ui.tree.bounds(ui.root).is_none_or(|bounds| {
            (bounds.width, bounds.height) != input.render_surface().logical_size()
        }) {
            ui.layout_with_app(SCENE, input, text, self);
        }
        let elapsed = Duration::from_secs_f32(input.delta_seconds.max(0.0));
        self.workspace
            .hierarchy
            .prepare(ui, &self.workspace.document.targets.objects, elapsed)?;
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
        self.dock.prepare(
            ui,
            &self.console_mount,
            CONSOLE,
            self.workspace.document.history.is_dirty(),
        );
        set_label(
            &mut ui.store,
            "editor.window_action",
            if self.console_window == PRIMARY {
                "Tear Out"
            } else {
                "Dock Back"
            },
        );
        if self.console_window != PRIMARY {
            ui.set_dock_drag_handle(find(ui, "console_window")?, CONSOLE);
        }
        self.console.sync(ui)
    }

    fn prepare_preview(&mut self, ui: &mut HostedSurface) -> Result<()> {
        self.dock.prepare(
            ui,
            &self.preview.mount,
            PREVIEW,
            self.workspace.document.history.is_dirty(),
        );
        set_label(
            &mut ui.store,
            "editor.preview_window_action",
            if self.preview_window == PRIMARY {
                "Tear Out"
            } else {
                "Dock Back"
            },
        );
        if self.preview_window != PRIMARY {
            ui.set_dock_drag_handle(find(ui, "preview_window")?, PREVIEW);
        }
        self.preview
            .prepare(ui, &self.workspace.studio.catalog, &self.workspace.document)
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
        let console_ok =
            self.console.count == LOG_COUNT + 1 && !self.console.rows.window.is_empty();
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
                            fallback_root: smoke.popup_fallback?,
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
            (Smoke::OpeningPopup { offset }, CONSOLE, window)
                if window != PRIMARY && smoke.popup_in_owner.get() && stats.draw_calls > 0 =>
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
                    ..
                } = &mut self.workspace;
                report(assets.sync(runtime.frame.tree, runtime.frame.store));
                runtime.flush([&mut *mount])?;
                hierarchy.flush(runtime.frame.tree, runtime.frame.store)?;
                inspector.flush_mount(runtime.frame.tree, runtime.frame.store)?;
                report(diagnostics.sync(
                    runtime.frame.tree,
                    runtime.frame.store,
                    &mut [mount, &mut hierarchy.mount, inspector.skin_mount()],
                ));
                Ok(())
            }
            PREVIEW => {
                runtime.flush([&mut self.preview.mount])?;
                self.preview
                    .flush_mount(runtime.frame.tree, runtime.frame.store)
            }
            _ => runtime.flush(self.frame_mounts(id)),
        }
    }

    fn paint_overlay(&mut self, id: SurfaceId) -> Option<&mut dyn PaintOverlay> {
        self.paint_surface = id;
        Some(self)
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
                if let Some(smoke) = &self.smoke
                    && matches!(smoke.step.get(), Smoke::OpeningPopup { .. })
                    && smoke
                        .popup_fallback
                        .is_some_and(|root| ui.tree.layer_surface(root) == Some(ui.root))
                {
                    smoke.popup_in_owner.set(true);
                }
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
        if id == PREVIEW {
            self.preview.capture_input(ui, event);
        }
        if id != SCENE {
            return false;
        }
        if let Some(target) = self.workspace.canvas.input(&mut ui.tree, ui.root, event) {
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
        let mut commands: Vec<_> = event
            .and_then(|event| self.dock.input(id, ui, event, response))
            .into_iter()
            .collect();
        match id {
            SCENE => {
                return report(
                    self.workspace
                        .actions(ui, event, response, clipboard, &self.dock, commands),
                )
                .unwrap_or_default();
            }
            PREVIEW => {
                if let Some(event) = event {
                    report(self.preview.route_input(
                        ui,
                        &self.workspace.studio.catalog,
                        event,
                        response,
                    ));
                }
                let mut forwarded = Vec::new();
                let actions: Vec<_> = ui.tree.drain_actions().collect();
                for action in actions {
                    if let Some(command) = self.dock.handle_action(ui, &action, id) {
                        commands.push(command);
                    } else if matches!(&action, UiAction::Trigger { action, .. } if ui.store.action_interner().resolve(*action) == Some("editor.preview_window"))
                    {
                        commands.push(if self.preview_window == PRIMARY {
                            docking::tear_out(PREVIEW)
                        } else {
                            HostCommand::Dock {
                                surface: PREVIEW,
                                window: PRIMARY,
                                placement: Default::default(),
                            }
                        });
                    } else {
                        forwarded.push(action);
                    }
                }
                for action in forwarded {
                    ui.tree.emit_action(action);
                }
                let result = self
                    .preview
                    .actions(
                        ui,
                        &self.workspace.studio.catalog,
                        &mut self.workspace.document,
                        response,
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
                if let Some(smoke) = &self.smoke
                    && smoke.popup_in_owner.get()
                    && matches!(smoke.step.get(), Smoke::Returning { .. })
                    && smoke
                        .popup_fallback
                        .is_some_and(|root| !ui.tree.layers().contains(root))
                {
                    smoke.popup_closed.set(true);
                }
            }
            OVERFLOW => {
                if let Some(smoke) = &self.smoke
                    && event.is_none()
                    && smoke.mode == SmokeMode::Commands
                    && matches!(smoke.step.get(), Smoke::Returning { .. })
                {
                    smoke.popup_closed.set(true);
                }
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
        let changed = match surface {
            CONSOLE => std::mem::replace(&mut self.console_window, window) != window,
            PREVIEW => std::mem::replace(&mut self.preview_window, window) != window,
            SCENE => {
                if let Some(started) = self.frame_started.take() {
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
                false
            }
            _ => false,
        };
        self.verify_presentation(surface, window, stats)
            .or_else(|| changed.then_some(HostCommand::Redraw(surface)))
            .into_iter()
            .collect()
    }

    fn dock_layout(&mut self, window: HostWindowId, layout: &WorkspaceLayout) {
        self.dock.update(window, layout);
    }

    fn workspace_panel_key(&self, id: SurfaceId) -> Option<&str> {
        docking::panel_key(id)
    }

    fn surface_role(&self, id: SurfaceId) -> fret_host::dock::SurfaceRole {
        if id == SCENE {
            fret_host::dock::SurfaceRole::Document
        } else {
            fret_host::dock::SurfaceRole::Utility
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
        *retained = Some(std::mem::replace(ui, placeholder));
    }

    fn restore_tab(&mut self, id: SurfaceId) -> Option<HostedSurface> {
        match id {
            CONSOLE => self.parked_console.take(),
            PREVIEW => self.parked_preview.take(),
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

    fn on_close(&mut self, plan: &ClosePlan, reason: fret_host::CloseReason) -> CloseDecision {
        if reason == fret_host::CloseReason::Window
            && plan.window() != PRIMARY
            && let [surface @ (CONSOLE | PREVIEW)] = plan.surfaces()
        {
            if self.drag_smoke() {
                return CloseDecision::Cancel;
            }
            if let Some(proxy) = &self.proxy
                && proxy
                    .send_event(HostEvent::Commands(vec![HostCommand::Dock {
                        surface: *surface,
                        window: PRIMARY,
                        placement: Default::default(),
                    }]))
                    .is_ok()
            {
                return CloseDecision::Cancel;
            }
        }
        CloseDecision::Allow
    }
}

impl PaintOverlay for Editor {
    fn bounds(&self, node: NodeId, bounds: Rect) -> Option<Rect> {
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
        self.dock.paint.bounds(node, bounds)
    }

    fn paint(&mut self, tree: &UiTree, context: PaintOverlayContext, out: &mut DrawList) {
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
        if self
            .dock
            .paint
            .bounds(context.node, context.bounds)
            .is_some()
        {
            self.dock.paint.paint(tree, context, out);
        }
    }
}

fn report<T, E: std::fmt::Display>(result: std::result::Result<T, E>) -> Option<T> {
    result.map_err(|error| eprintln!("editor: {error}")).ok()
}

fn route_editor_binding(ui: &mut HostedSurface, action: UiAction) -> Option<fret_data::PathId> {
    if let Some(UiAction::SetPath {
        path,
        phase: EditPhase::Commit,
        mode: EditMode::Absolute(value),
        ..
    }) = ui.store.route_action(ui.tree.id(), action)
    {
        let _ = ui.store.set(path, value);
        Some(path)
    } else {
        None
    }
}

const OUTLINER: &[u8] = br#"
    import "@fret-ui/studio/components/workbench_outliner.fret" as=studio
    import "@fret-ui/studio/themes/dark.fret" as=studio
    theme dark color-scheme=dark { import "@fret-ui/studio/themes/dark.fret" as=studio; }
    theme light color-scheme=light { import "@fret-ui/studio/themes/light.fret" as=studio; }
    theme high-contrast high-contrast=#true { import "@fret-ui/studio/themes/high-contrast.fret" as=studio; }
    template EditorOutliner {
        use "studio::WorkbenchOutliner" query="{editor.outliner_query}" on_rename="editor.outliner_commit"
    }
"#;

const INSPECTOR: &[u8] = br#"
    import "@fret-ui/studio/components/workbench_inspector.fret" as=studio
    import "@fret-ui/studio/components/workbench_preview.fret" as=studio
    import "@fret-ui/studio/themes/dark.fret" as=studio
    theme dark color-scheme=dark { import "@fret-ui/studio/themes/dark.fret" as=studio; }
    theme light color-scheme=light { import "@fret-ui/studio/themes/light.fret" as=studio; }
    theme high-contrast high-contrast=#true { import "@fret-ui/studio/themes/high-contrast.fret" as=studio; }
"#;

fn load_editor_sources() -> Result<(UiBlueprint, Arc<CompiledModule>, UiBlueprint)> {
    let dir = std::env::var_os("FRET_EXAMPLES_DIR").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples"),
        PathBuf::from,
    );
    let path = dir.join("editor.fret");
    let source = std::fs::read_to_string(&path)
        .map_err(|error| format!("could not read {}: {error}", path.display()))?;
    let mut sources = MemoryAssetProvider::default();
    sources.insert(
        "editor.fret",
        AssetBytes::Shared(source.into_bytes().into()),
    )?;
    sources.insert("outliner.fret", AssetBytes::Static(OUTLINER))?;
    sources.insert("inspector.fret", AssetBytes::Static(INSPECTOR))?;
    let mut assets = CompositeAssetProvider::new(sources, BuiltinAssetProvider::new())?;
    let mut load = |path| -> Result<UiBlueprint> {
        match load_blueprint(&mut assets, &AssetUri::new(path)?)? {
            LoadOutcome::Ready(blueprint) => Ok(blueprint),
            LoadOutcome::Pending { .. } => Err(format!("editor source {path} is pending").into()),
        }
    };
    Ok((
        load("editor.fret")?,
        load("outliner.fret")?.compile(fret_base::CONTROL_TAGS)?,
        load("inspector.fret")?,
    ))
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
) -> Result<(HostedSurface, MountedBlueprint)> {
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
    let mut ui = HostedSurface::new(tree, store, Default::default(), mount.root());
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

fn tear_out() -> HostCommand {
    docking::tear_out(CONSOLE)
}

fn dock_back() -> HostCommand {
    HostCommand::Dock {
        surface: CONSOLE,
        window: PRIMARY,
        placement: Default::default(),
    }
}

pub(super) fn run() -> Result<()> {
    let mut mode = None;
    let mut headless = false;
    let mut enforce = false;
    let mut dump_dir = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--smoke" if mode.is_none() && !headless => mode = Some(SmokeMode::Commands),
            "--smoke-drag" if mode.is_none() && !headless => mode = Some(SmokeMode::Drag),
            "--headless" if mode.is_none() => headless = true,
            "--enforce-budget" if mode.is_none() => enforce = true,
            "--dump-dir" if mode.is_none() => {
                let path = args.next().ok_or("--dump-dir requires a path")?;
                dump_dir = Some(std::path::PathBuf::from(path));
                headless = true;
            }
            _ => {
                return Err(
                    "usage: editor [--smoke | --smoke-drag | --headless [--enforce-budget] [--dump-dir <dir>]]"
                        .into(),
                );
            }
        }
    }
    if enforce && !headless {
        return Err(
            "usage: editor [--smoke | --smoke-drag | --headless [--enforce-budget] [--dump-dir <dir>]]"
                .into(),
        );
    }
    if headless {
        return headless::run(enforce, dump_dir);
    }
    let mut text = editor_fonts(true);
    let (mut editor, primary, mut console, preview) = Editor::new(&mut text)?;
    let popup_fallback =
        (mode == Some(SmokeMode::Commands)).then(|| smoke_popup_content(&mut console.tree));
    let mut host = HostSession::new(config("Fret Editor", SIZE), primary);
    *host.text_cache_mut() = text;
    if !host.add_tab(CONSOLE, console, KeepLifecycle::Keep) {
        return Err("could not register the Console tab".into());
    }
    if !host.add_tab(PREVIEW, preview, KeepLifecycle::Keep) {
        return Err("could not register the Preview tab".into());
    }
    host.restore_workspace(&docking::initial_layout(), docking::panel_id, &[])?;
    let smoke = mode.map(|mode| SmokeRun {
        mode,
        step: Rc::new(Cell::new(Smoke::Scene)),
        popup_closed: Rc::new(Cell::new(false)),
        popup_fallback,
        popup_in_owner: Cell::new(false),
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
