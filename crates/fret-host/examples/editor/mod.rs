mod headless;
mod lists;
mod model;
mod scene;
mod studio;
#[cfg(feature = "vello")]
mod vector;

use std::{
    cell::Cell,
    collections::VecDeque,
    path::{Path, PathBuf},
    rc::Rc,
    sync::Arc,
    time::Duration,
};

use fret_core::behaviors::{KeepLifecycle, Placement};
use fret_core::layout::Length;
use fret_core::text::{Blob, TextLayoutCache};
use fret_core::{
    EditMode, EditPhase, InputEvent, InputResponse, NodeId, NodeKind, NodeStyle, SeatId, UiAction,
    UiTree, UiValue,
};
use fret_data::asset::{
    AssetBytes, AssetUri, CompositeAssetProvider, LoadOutcome, MemoryAssetProvider, load_blueprint,
};
use fret_data::frame::SurfaceFrameInput;
use fret_data::patch::{EnvironmentScope, MountOptions, MountedBlueprint};
use fret_data::{DataStore, UiBlueprint};
use fret_host::dock::{CloseDecision, ClosePlan, HostWindowId, SurfaceId};
use fret_host::session::{
    ClipboardService, HostApp, HostCommand, HostConfig, HostEvent, HostSession, HostedSurface,
    NativePopup, RedrawPolicy, SharedGpuContext,
};
#[cfg(feature = "vello")]
use fret_host::session::{HostError, VectorFrame};
use fret_render::{Color, UiSurface};
use fret_ui_assets::BuiltinAssetProvider;
use fret_wgpu::{BatchBreak, FrameStats, WgpuUiRenderer};
use fret_widgets::devtools::{VisualAction, VisualBatchTrace, VisualInspector};
use fret_widgets::primitives::{TreeDrop, TreeReparent, Widgets};
use fret_widgets::property_inspector::InspectorAction;
use fret_widgets::{BuiltInspector, InspectorEdit, MergeMode, TargetId, WIDGET_TAGS};
use winit::event_loop::EventLoopProxy;

use lists::{Console, Hierarchy, LOG_COUNT};
use model::{Document, DocumentEdit};
use scene::{Camera, SceneGpu};
use studio::{Preview, Studio};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const SCENE: SurfaceId = SurfaceId(1);
const CONSOLE: SurfaceId = SurfaceId(2);
const OVERFLOW: SurfaceId = SurfaceId(3);
const PREVIEW: SurfaceId = SurfaceId(4);
const PRIMARY: HostWindowId = HostWindowId(1);
const SIZE: [u32; 2] = [1280, 760];
const FLOAT_SIZE: [u32; 2] = [880, 540];
const SCENE_TEXTURES: u32 = if cfg!(feature = "vello") { 3 } else { 1 };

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
    inspector: BuiltInspector,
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
        clipboard: &mut ClipboardService,
        text: &mut TextLayoutCache,
    ) -> Result<Vec<HostCommand>> {
        let mut commands = Vec::new();
        if self.sync_preview_history(ui)? {
            commands.push(HostCommand::Redraw(PREVIEW));
        }
        self.scene_dirty |= self
            .camera
            .input(&mut ui.tree, self.viewport, event, response);
        if let Some(event) = event {
            self.inspector
                .resize_labels(&mut ui.tree, &mut ui.store, event, response)?;
        }
        if ui
            .tree
            .pending_actions()
            .iter()
            .any(|action| HistoryDirection::from_action(&ui.store, action).is_some())
        {
            ui.widgets.suspend(&mut ui.tree, self.inspector.root);
        }
        self.scene_dirty |= self.studio.color_input(
            ui,
            event,
            response,
            &mut self.inspector,
            &mut self.document,
        )?;
        loop {
            let actions = self.inspector.drain_target_actions(
                &mut ui.tree,
                &mut ui.store,
                &mut ui.widgets,
                &mut self.document.targets,
                &mut self.document.history,
                response,
            )?;
            for action in actions {
                match action {
                    InspectorAction::BatchApplied(_) => self.scene_dirty = true,
                    InspectorAction::Forward(action) => {
                        self.scene_action(ui, action, clipboard, text, &mut commands)?;
                    }
                    _ => {}
                }
            }
            let actions = ui.store.drain_actions(&mut ui.tree);
            if actions.is_empty() {
                break;
            }
            for action in actions {
                self.scene_action(ui, action, clipboard, text, &mut commands)?;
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
        text: &mut TextLayoutCache,
        commands: &mut Vec<HostCommand>,
    ) -> Result<()> {
        if self.visual_action(ui, &action, text) {
            return Ok(());
        }
        if let Some(direction) = HistoryDirection::from_action(&ui.store, &action) {
            if self.replay(ui, direction)? {
                commands.push(HostCommand::Redraw(PREVIEW));
            }
            return Ok(());
        }
        let action = match action {
            action @ UiAction::SetPath { .. } => {
                if let Some(UiAction::SetPath {
                    path,
                    phase: EditPhase::Commit,
                    mode: EditMode::Absolute(value),
                    ..
                }) = ui.store.route_action(ui.tree.id(), action)
                {
                    let _ = ui.store.set(path, value);
                }
                return Ok(());
            }
            action => action,
        };
        if self
            .studio
            .handle_action(ui, &action, clipboard, &self.inspector, &self.document)?
        {
            return Ok(());
        }
        let UiAction::Trigger {
            action, payload, ..
        } = action
        else {
            return Ok(());
        };
        match ui.store.action_interner().resolve(action) {
            Some("editor.selection_change") => {
                let mut selection = payload
                    .as_ref()
                    .and_then(UiValue::as_list)
                    .unwrap_or_default()
                    .iter()
                    .filter_map(|value| Some(TargetId(value.as_str()?.parse().ok()?)))
                    .collect::<Vec<_>>();
                selection.sort_unstable_by_key(|id| id.0);
                self.set_selection(ui, selection)?;
            }
            Some("editor.reparent") => {
                if let Some(drop) = payload.as_ref().and_then(TreeDrop::from_value)
                    && let Some(Ok(edit)) =
                        ui.widgets
                            .edit_tree_model(&mut ui.tree, self.hierarchy.outline, |model| {
                                model.reparent_with_undo(&drop)
                            })
                {
                    self.document.history.push_with(
                        "Reparent objects",
                        [DocumentEdit::Reparent(edit)],
                        MergeMode::Disable,
                        true,
                    );
                    set_label(&mut ui.store, "editor.status", "Objects moved");
                }
            }
            Some("editor.rename") => {
                self.start_rename(ui, payload.as_ref().and_then(UiValue::as_str))?
            }
            Some("editor.rename_cancel") => self.finish_rename(ui, false)?,
            Some("editor.rename_commit") => self.finish_rename(ui, true)?,
            Some("editor.delete") => self.delete(
                ui,
                payload
                    .as_ref()
                    .and_then(UiValue::as_list)
                    .unwrap_or_default(),
            )?,
            Some("editor.reset_camera") => {
                self.camera = Camera::default();
                self.camera.snap = self.snap(ui);
                self.scene_dirty = true;
            }
            Some("editor.toggle_snap") => {
                let snap = !self.snap(ui);
                let _ = self.mount.set_local(
                    &mut ui.store,
                    self.mount.root_instance(),
                    "editor_snap",
                    UiValue::Bool(snap),
                );
                self.update_snap(ui);
            }
            Some("editor.show_console") => commands.push(HostCommand::Show(CONSOLE)),
            Some("editor.show_preview") => commands.push(HostCommand::TearOut {
                surface: PREVIEW,
                config: config("Fret Editor · Preview", [432, 400]),
            }),
            Some("editor.mark_saved") => {
                self.document.history.mark_saved();
                set_label(&mut ui.store, "editor.status", "Save point set");
            }
            Some("editor.help") => set_label(
                &mut ui.store,
                "editor.status",
                "F2 Rename  ·  Shift+F10 Context menu  ·  Drag assets to Preview",
            ),
            _ => {}
        }
        Ok(())
    }

    fn set_selection(&mut self, ui: &mut HostedSurface, selection: Vec<TargetId>) -> Result<()> {
        if selection != self.selected {
            self.studio
                .cancel_color(ui, &mut self.inspector, &mut self.document)?;
            self.inspector.set_selection(
                &mut ui.tree,
                &mut ui.store,
                &mut ui.widgets,
                &mut self.document.targets,
                &mut self.document.history,
                &selection,
            )?;
            if let Some(active) = ui
                .widgets
                .tree_active_key(self.hierarchy.outline, SeatId::PRIMARY)
                .and_then(|key| key.as_str().parse::<usize>().ok())
                .or_else(|| selection.first().map(|id| id.0 as usize))
            {
                self.active = active;
            }
            self.selected = selection;
            self.studio
                .refresh_color(ui, &self.inspector, &self.document);
            self.scene_dirty = true;
            set_label(
                &mut ui.store,
                "editor.selection_label",
                format!("{} selected", self.selected.len()),
            );
        }
        Ok(())
    }

    fn replay(&mut self, ui: &mut HostedSurface, direction: HistoryDirection) -> Result<bool> {
        self.studio
            .cancel_color(ui, &mut self.inspector, &mut self.document)?;
        let outline = self.hierarchy.outline;
        let changed = self.replay_document(direction, |edit| {
            ui.widgets
                .edit_tree_model(&mut ui.tree, outline, |model| match direction {
                    HistoryDirection::Redo => model.redo_reparent(edit),
                    HistoryDirection::Undo => model.undo_reparent(edit),
                })
                .ok_or("Outliner model unavailable")??;
            Ok(())
        })?;
        if changed {
            self.refresh_inspector(ui)?;
            self.refresh_after_preview_replay = false;
        }
        Ok(changed)
    }

    fn replay_document(
        &mut self,
        direction: HistoryDirection,
        reparent: impl FnOnce(&TreeReparent) -> Result<()>,
    ) -> Result<bool> {
        let Document { targets, history } = &mut self.document;
        let catalog = &self.studio.catalog;
        let apply = |edits: &[DocumentEdit]| {
            if let [DocumentEdit::Reparent(edit)] = edits {
                return reparent(edit);
            }
            let properties = edits
                .iter()
                .map(|edit| match edit {
                    DocumentEdit::Property(edit) => Ok(edit.clone()),
                    _ => Err("mixed document edit"),
                })
                .collect::<std::result::Result<Vec<_>, _>>()?;
            match direction {
                HistoryDirection::Redo => {
                    InspectorEdit::try_redo_with_assets(&properties, targets, catalog)?
                }
                HistoryDirection::Undo => {
                    InspectorEdit::try_undo_with_assets(&properties, targets, catalog)?
                }
            }
            Ok(())
        };
        let changed = match direction {
            HistoryDirection::Redo => history.try_redo(apply)?,
            HistoryDirection::Undo => history.try_undo(apply)?,
        };
        self.scene_dirty |= changed;
        Ok(changed)
    }

    fn replay_from_preview(&mut self, direction: HistoryDirection) -> Result<bool> {
        let entry = match direction {
            HistoryDirection::Undo => self.document.history.undo_entry(),
            HistoryDirection::Redo => self.document.history.redo_entry(),
        };
        // Reparenting edits the Scene surface's Outliner model.
        if !self.preview_replays.is_empty()
            || entry.is_some_and(|entry| {
                matches!(entry.commands.as_slice(), [DocumentEdit::Reparent(_)])
            })
        {
            self.preview_replays.push_back(direction);
            return Ok(true);
        }
        let changed = self.replay_document(direction, |_| Err("Outliner unavailable".into()))?;
        self.refresh_after_preview_replay |= changed;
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

    fn start_rename(&mut self, ui: &mut HostedSurface, key: Option<&str>) -> Result<()> {
        let Some(key) = key else { return Ok(()) };
        let Some(row) = ui
            .widgets
            .tree_model(self.hierarchy.outline)
            .and_then(|model| model.row(key))
        else {
            return Ok(());
        };
        set_label(
            &mut ui.store,
            &self.mount.namespace().qualify("editor_rename"),
            row.label.as_str(),
        );
        set_label(&mut ui.store, "editor.rename_key", key);
        set_value(&mut ui.store, "editor.rename_open", UiValue::Bool(true));
        let _ = ui
            .widgets
            .set_tree_rename_row(&mut ui.tree, self.hierarchy.outline, Some(key));
        Ok(())
    }

    fn finish_rename(&mut self, ui: &mut HostedSurface, commit: bool) -> Result<()> {
        if commit
            && let Some(key) = get_str(&ui.store, "editor.rename_key").map(str::to_owned)
            && let Some(label) =
                get_str(&ui.store, &self.mount.namespace().qualify("editor_rename"))
                    .map(str::trim)
                    .filter(|label| !label.is_empty())
                    .map(str::to_owned)
            && let Ok(index) = key.parse::<usize>()
            && let Some(object) = self.document.targets.objects.get_mut(index)
            && ui
                .widgets
                .edit_tree_model(&mut ui.tree, self.hierarchy.outline, |model| {
                    model.set_label(&key, label.as_str())
                })
                == Some(true)
        {
            object.name = label;
            self.refresh_inspector(ui)?;
        }
        set_value(&mut ui.store, "editor.rename_open", UiValue::Bool(false));
        let _ = ui
            .widgets
            .set_tree_rename_row(&mut ui.tree, self.hierarchy.outline, None);
        Ok(())
    }

    fn delete(&mut self, ui: &mut HostedSurface, keys: &[UiValue]) -> Result<()> {
        self.set_selection(ui, Vec::new())?;
        set_value(
            &mut ui.store,
            "editor.selection",
            UiValue::List(Default::default()),
        );
        let removed = ui
            .widgets
            .edit_tree_model(&mut ui.tree, self.hierarchy.outline, |model| {
                model.remove_many(keys.iter().filter_map(UiValue::as_str))
            })
            .ok_or("Outliner model unavailable")?;
        for key in removed {
            if let Ok(index) = key.as_str().parse::<usize>()
                && let Some(object) = self.document.targets.objects.get_mut(index)
            {
                object.alive = false;
            }
        }
        self.scene_dirty = true;
        Ok(())
    }

    fn visual_action(
        &mut self,
        ui: &mut HostedSurface,
        action: &UiAction,
        text: &mut TextLayoutCache,
    ) -> bool {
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
            if let Err(error) =
                panel.close(&mut ui.tree, &mut ui.store, &mut [&mut self.mount], text)
            {
                eprintln!("Visual Inspector: {error}");
            }
        }
        response != VisualAction::Forward
    }

    fn refresh_inspector(&mut self, ui: &mut HostedSurface) -> Result<()> {
        self.inspector.refresh_targets(
            &mut ui.tree,
            &mut ui.store,
            &mut ui.widgets,
            &self.document.targets,
        )?;
        self.studio
            .refresh_color(ui, &self.inspector, &self.document);
        Ok(())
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
        match count {
            0 => set_label(&mut ui.store, "editor.undo_label", "Undo"),
            count => set_label(
                &mut ui.store,
                "editor.undo_label",
                format!("Undo ({count})"),
            ),
        }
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
}

struct Editor {
    workspace: Workspace,
    console: Console,
    console_mount: MountedBlueprint,
    preview: Preview,
    console_window: HostWindowId,
    proxy: Option<EventLoopProxy<HostEvent>>,
    smoke: Option<SmokeRun>,
}

impl Editor {
    fn new(
        text: &mut TextLayoutCache,
    ) -> Result<(Self, HostedSurface, HostedSurface, HostedSurface)> {
        let (blueprint, skin) = load_editor_sources()?;

        let document = Document::default();
        let selected = vec![TargetId(0)];
        let mut store = DataStore::new();
        Studio::seed(&mut store);
        set_value(
            &mut store,
            "editor.hierarchy",
            UiValue::List(Default::default()),
        );
        set_value(
            &mut store,
            "editor.selection",
            UiValue::List(["0".into()].into_iter().collect()),
        );
        set_label(&mut store, "editor.selection_label", "1 selected");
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
        let (mut primary, mut mount) =
            mount_surface(blueprint.clone(), "EditorWorkspace", store, text)?;
        let viewport = find(&primary, "viewport")?;
        primary
            .tree
            .node_mut(viewport)
            .and_then(|mut node| {
                node.set_viewport_content_size(Some(scene::EXTENT.map(|n| n as f32)))
            })
            .unwrap_or_default();
        let mut inspector = BuiltInspector::from_targets_with_environment(
            &mut primary.tree,
            &mut primary.store,
            &mut primary.widgets,
            &document.targets,
            &selected,
            skin.clone(),
            EnvironmentScope::Shared(primary.root),
        )?;
        let fields = find(&primary, "inspector_fields")?;
        primary.tree.append_child(fields, inspector.root)?;
        inspector.set_color_swatch_action(&mut primary.store, Some("editor.color_show"));
        let studio = Studio::new(&mut primary, &mount, &inspector, &document)?;
        primary.flush_with_mount_deltas(
            text,
            std::iter::once(&mut mount).chain(inspector.skin_mount()),
            |_, _, _, _| {},
        )?;
        primary.layout(screen(SIZE), text);
        let outline = find(&primary, "outline")?;
        let panel = find(&primary, "rows")?;
        debug_assert!(
            primary
                .widgets
                .tree_model(outline)
                .is_some_and(|model| model.visible().is_empty())
        );
        let fixed_nodes = primary.tree.len();
        set_value(
            &mut primary.store,
            "editor.hierarchy",
            Hierarchy::model_rows(&document.targets.objects),
        );
        primary.flush_with_mount_deltas(text, [&mut mount], |_, _, _, _| {})?;
        primary.layout(screen(SIZE), text);
        let hierarchy = Hierarchy::new(&primary, outline, panel, fixed_nodes)?;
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
            mount_surface(blueprint.clone(), "EditorConsole", store, text)?;
        let dock_grip = find(&console_ui, "console_window")?;
        console_ui.set_dock_drag_handle(dock_grip, CONSOLE);
        let console = Console::new(
            &console_ui,
            &console_mount,
            find(&console_ui, "console_list")?,
        )?;
        console_ui.layout(screen(SIZE), text);
        let (preview, preview_ui) = Preview::new(blueprint, skin, &workspace.document, text)?;

        Ok((
            Self {
                workspace,
                console,
                console_mount,
                preview,
                console_window: PRIMARY,
                proxy: None,
                smoke: None,
            },
            primary,
            console_ui,
            preview_ui,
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
                Some("editor.clear_log") => self.console.clear(ui),
                _ => ui.tree.emit_action(action),
            }
        }
        commands
    }

    fn prepare_scene(
        &mut self,
        ui: &mut HostedSurface,
        input: SurfaceFrameInput,
        text: &mut TextLayoutCache,
    ) -> bool {
        self.workspace.update_snap(ui);
        self.workspace.update_history_label(ui);
        self.workspace.studio.refresh_toolbar(ui);
        if self.workspace.visual.is_some() {
            ui.layout_with_app(SCENE, input, text, self);
        }
        self.workspace.visual.as_mut().is_some_and(|panel| {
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
            SCENE => [
                Some(&mut self.workspace.mount),
                self.workspace.inspector.skin_mount(),
            ],
            CONSOLE => [Some(&mut self.console_mount), None],
            PREVIEW => [
                Some(&mut self.preview.mount),
                self.preview.inspector.skin_mount(),
            ],
            _ => [None, None],
        }
        .into_iter()
        .flatten()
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
        if id == SCENE {
            let replayed = self
                .workspace
                .sync_preview_history(ui)
                .unwrap_or_else(|error| {
                    eprintln!("editor history: {error}");
                    false
                });
            let redraw = self.prepare_scene(ui, input, text);
            self.workspace
                .draw_scene(ui, &gpu.device, &gpu.queue, &mut gpu.renderer, encoder);
            return fret_host::FrameRequests {
                redraw: if redraw {
                    RedrawPolicy::Continuous
                } else {
                    RedrawPolicy::OnDemand
                },
                siblings: replayed.then_some(PREVIEW).into_iter().collect(),
            };
        } else if id == CONSOLE {
            self.prepare_console(ui);
        } else if id == PREVIEW {
            self.preview
                .prepare(ui, &self.workspace.studio.catalog, &self.workspace.document)
                .expect("Preview bindings");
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
            let size = self.workspace.document.targets.objects[self.workspace.active].size;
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
        clipboard: &mut ClipboardService,
        text: &mut TextLayoutCache,
    ) -> Vec<HostCommand> {
        match id {
            SCENE => self
                .workspace
                .actions(ui, event, response, clipboard, text)
                .unwrap_or_else(|error| {
                    eprintln!("editor action: {error}");
                    Vec::new()
                }),
            PREVIEW => {
                let actions = self.preview.actions(
                    ui,
                    &self.workspace.studio.catalog,
                    &mut self.workspace.document,
                    response,
                );
                let result = actions.and_then(|(mut changed, replays)| {
                    for direction in replays {
                        changed |= self.workspace.replay_from_preview(direction)?;
                    }
                    self.preview.prepare(
                        ui,
                        &self.workspace.studio.catalog,
                        &self.workspace.document,
                    )?;
                    Ok(changed)
                });
                match result {
                    Ok(true) => vec![HostCommand::Redraw(SCENE)],
                    Ok(false) => Vec::new(),
                    Err(error) => {
                        eprintln!("preview action: {error}");
                        Vec::new()
                    }
                }
            }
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

fn load_editor_sources() -> Result<(UiBlueprint, UiBlueprint)> {
    const SKIN: &[u8] = br#"
        import "@fret-ui/studio/components/property_row.fret"
        import "@fret-ui/studio/components/vec3_row.fret"
        import "@fret-ui/studio/components/scrub_number.fret"
        import "@fret-ui/studio/components/asset_picker_popover.fret"
        import "@fret-ui/studio/themes/dark.fret"
        theme dark color-scheme=dark { import "@fret-ui/studio/themes/dark.fret"; }
        theme light color-scheme=light { import "@fret-ui/studio/themes/light.fret"; }
        theme high-contrast high-contrast=#true { import "@fret-ui/studio/themes/high-contrast.fret"; }
    "#;
    let dir = std::env::var_os("FRET_EXAMPLES_DIR").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../examples"),
        PathBuf::from,
    );
    let path = dir.join("editor.fret");
    let source = std::fs::read(&path)
        .map_err(|error| format!("could not read {}: {error}", path.display()))?;
    let mut sources = MemoryAssetProvider::default();
    sources.insert("editor.fret", AssetBytes::Shared(source.into()))?;
    sources.insert("inspector.fret", AssetBytes::Static(SKIN))?;
    let mut assets = CompositeAssetProvider::new(sources, BuiltinAssetProvider::new())?;
    let mut load = |path| -> Result<UiBlueprint> {
        match load_blueprint(&mut assets, &AssetUri::new(path)?)? {
            LoadOutcome::Ready(blueprint) => Ok(blueprint),
            LoadOutcome::Pending { .. } => Err(format!("editor source {path} is pending").into()),
        }
    };
    Ok((load("editor.fret")?, load("inspector.fret")?))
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
    let tags = [WIDGET_TAGS, &[fret_grid::DATA_GRID_TAG]].concat();
    let mut mount = blueprint.compile(&tags)?.mount(
        &mut tree,
        &mut store,
        template,
        MountOptions {
            track_changes: true,
            ..Default::default()
        },
    )?;
    let mut ui = HostedSurface::new(tree, store, Widgets::default(), mount.root());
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
    let (mut editor, primary, console, preview) = Editor::new(&mut text)?;
    let mut host = HostSession::new(config("Fret Editor", SIZE), primary);
    *host.text_cache_mut() = text;
    if !host.add_tab(CONSOLE, console, KeepLifecycle::Keep) {
        return Err("could not register the Console tab".into());
    }
    if !host.add_tab(PREVIEW, preview, KeepLifecycle::Keep) {
        return Err("could not register the Preview tab".into());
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
