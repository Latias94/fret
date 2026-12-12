use std::{
    collections::{BTreeMap, btree_map::Entry},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use fret_base::{
    BaseRuntime, CONTROL_TAGS, Toast, ToastTimer, TreeViewSkin, UiSurfaceRuntime, WriteOutcome,
    WriteRejection,
};
use fret_core::{
    ActionId, ChangeSource, CommandAvailability, CommandContext, CommandDescriptor, EditPhase,
    InputEvent, InputResponse, NodeId, PointerButton, PointerId, UiAction, UiTree, UiValue,
    behaviors::KeepLifecycle,
    input::PointerPhase,
    semantics::SemanticsRole,
    text::{Blob, GenericFamily, TextLayoutCache},
};
use fret_data::{
    BlueprintError, ColorScheme, DataStore, SurfaceEnvironment, UiBlueprint,
    frame::SurfaceFrameInput,
    patch::{CustomTagSpec, EnvironmentScope, MountOptions, MountedBlueprint},
};
use fret_grid::DATA_GRID_TAG;
use fret_host::{
    HostWindowId, SurfaceId,
    session::{
        ClipboardService, FrameRequests, HostApp, HostCommand, HostConfig, HostEnvironment,
        HostSession, HostedSurface, RedrawPolicy,
    },
};
use fret_render::{Color, UiSurface};
use fret_table::DATA_TABLE_TAG;
use winit::window::Theme;

mod collections;
#[path = "../support/package.rs"]
mod package;
mod settings;
mod stories;
mod verification;

use collections::GalleryCollections;
use settings::SettingsForm;
use stories::{StoryCatalog, StoryFixture, StoryMotion};
use verification::{gallery_key, select_page, verify_settings, verify_staples};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
type GallerySurface = (SurfaceId, Box<HostedSurface>);
type GallerySurfaces = [GallerySurface; 3];

const APP_SURFACE: SurfaceId = SurfaceId::ROOT;
const STUDIO_SURFACE: SurfaceId = SurfaceId(2);
const DUAL_SURFACE: SurfaceId = SurfaceId(3);
const WINDOW_SIZE: [u32; 2] = [1220, 860];
const HEADLESS_TARGET: fret_wgpu::PassTargetKey =
    fret_wgpu::PassTargetKey::new(wgpu::TextureFormat::Rgba8UnormSrgb);
const PALETTE_OPEN: &str = "showcase.palette.open";
const PALETTE_OPEN_PATH: &str = "showcase.palette_open";
const PALETTE_RESULTS_PATH: &str = "showcase.palette_results";
const EXPORT_PNG: &str = "fret-ui-app.command.export-png";
const EXPORT_JPEG: &str = "fret-ui-app.command.export-jpeg";
const RENAME_ROW: &str = "fret-ui-studio.outliner.rename";
const OPEN_STORY: &str = "showcase.story.";
const MENU_SELECTION: &str = "gallery.menu_selection";
const OUTLINER_SELECTION: &str = "gallery.outliner_selection";
const RENDER_QUALITY: &str = "gallery.render_quality";

const GALLERY_CHROME: &str = include_str!("chrome.fret");

const APP_SHOWCASE: &str = include_str!("app_showcase.fret");
const SHOWCASE: &str = include_str!("showcase.fret");
const OUTLINER_ROW: &str = include_str!("outliner_row.fret");
const REGISTRIES: &[(&str, &str)] = &[
    ("app", "fret-ui-app"),
    ("studio", "fret-ui-studio"),
    ("icons", "fret-ui-icons"),
    ("stories", "stories"),
];

fn text(value: &str) -> UiValue {
    UiValue::Str(Arc::from(value))
}

fn record(values: impl IntoIterator<Item = (&'static str, UiValue)>) -> UiValue {
    UiValue::Object(Arc::new(
        values
            .into_iter()
            .map(|(key, value)| (key.into(), value))
            .collect(),
    ))
}

fn set_list(store: &mut DataStore, name: &str, items: impl IntoIterator<Item = UiValue>) {
    let path = store.path(name);
    let _ = store.set(path, UiValue::List(items.into_iter().collect()));
}

fn set_str(store: &mut DataStore, name: &str, value: &str) {
    let path = store.path(name);
    let _ = store.set(path, text(value));
}

fn seed_showcase_chrome(store: &mut DataStore) {
    let open = store.path(PALETTE_OPEN_PATH);
    let _ = store.set(open, UiValue::Bool(false));
    set_list(store, PALETTE_RESULTS_PATH, []);
    set_str(store, "showcase.theme", "dark");
    set_str(
        store,
        "showcase.status",
        "Interactive showcase - click any control or switch view/theme/RTL",
    );
    set_str(
        store,
        "showcase.palette_shortcut",
        if cfg!(target_os = "macos") {
            "⌘⇧P"
        } else {
            "Ctrl+Shift+P"
        },
    );
}

fn seed_gallery_store() -> DataStore {
    let mut store = DataStore::new();
    seed_showcase_chrome(&mut store);
    SettingsForm::seed(&mut store);
    set_str(&mut store, RENDER_QUALITY, "Balanced");
    stories::seed_disclosure(
        &mut store,
        [
            ("Overview", "Current preview"),
            ("History", "Recent exports"),
        ],
        [
            (1, "Preview", "PNG · sRGB · 1920 × 1080"),
            (2, "Output", "Keep the approved preview."),
        ],
    );
    set_list(
        &mut store,
        "gallery.export_columns",
        collections::EXPORT_COLUMNS
            .map(|(id, label)| record([("id", id.into()), ("label", text(label))])),
    );
    set_list(
        &mut store,
        "gallery.menu_items",
        [
            menu_item(1, "Duplicate", [("shortcut", text("D"))]),
            menu_item(2, "", [("separator", true.into())]),
            menu_item(3, "Include grid", [("kind", text("checkbox"))]),
            menu_item(
                4,
                "Export",
                [(
                    "items",
                    UiValue::List([menu_item(5, "PNG", []), menu_item(6, "JPEG", [])].into()),
                )],
            ),
            menu_item(7, "Archive", [("disabled", true.into())]),
        ],
    );
    store
}

fn menu_item(
    id: u64,
    label: &str,
    overrides: impl IntoIterator<Item = (&'static str, UiValue)>,
) -> UiValue {
    record(
        [
            ("id", id.into()),
            ("label", text(label)),
            ("shortcut", UiValue::Null),
            ("icon", UiValue::Null),
            ("variant", text("default")),
            ("disabled", false.into()),
            ("checked", UiValue::Null),
            ("default_checked", false.into()),
            ("group", UiValue::Null),
            ("kind", text("item")),
            ("separator", false.into()),
            ("close_on_select", UiValue::Null),
            ("items", UiValue::List(Default::default())),
        ]
        .into_iter()
        .chain(overrides),
    )
}

fn custom_tags() -> Vec<CustomTagSpec> {
    [
        CONTROL_TAGS,
        fret_datetime::mount::DATETIME_TAGS,
        &[
            DATA_TABLE_TAG,
            DATA_GRID_TAG,
            fret_inspector::ModelInspectorParts::TAG_SPEC,
            fret_inspector::color::ColorPickerParts::tag("hdr_color_picker"),
            fret_inspector::asset::ASSET_PICKER_TAG,
        ],
        fret_devtools::DevToolsParts::TAGS,
    ]
    .concat()
}

fn palette_panel(ui: &HostedSurface) -> Option<fret_core::NodeId> {
    ui.tree
        .surface_layers(ui.root)
        .rfind(|layer| ui.tree.key(layer.root) == Some("command_palette_panel"))
        .map(|layer| layer.root)
}

fn mount_showcase(
    id: SurfaceId,
    blueprint: UiBlueprint,
    tags: &[CustomTagSpec],
    mounts: &mut BTreeMap<SurfaceId, MountedBlueprint>,
) -> Result<GallerySurface> {
    let mut ui = showcase_surface(id);
    let mount = mount_gallery_blueprint(
        id,
        blueprint,
        tags,
        match id {
            APP_SURFACE => "AppShowcase",
            STUDIO_SURFACE => "StudioShowcase",
            DUAL_SURFACE => "DualShowcase",
            _ => return Err("not a showcase surface".into()),
        },
        &mut ui,
        MountOptions::default(),
    )?;
    ui.controls.attach(&mut ui.tree, &mut ui.store, &mount)?;
    if id != APP_SURFACE {
        attach_outliner_rows(&mut ui, &mount)?;
    }
    mounts.insert(id, mount);
    Ok((id, ui))
}

fn showcase_surface(id: SurfaceId) -> Box<HostedSurface> {
    let mut store = seed_gallery_store();
    if id != APP_SURFACE {
        StoryFixture::StudioWorkspace.seed(&mut store);
    }
    new_gallery_surface(store)
}

#[cfg(test)]
fn mount_gallery(
    id: SurfaceId,
    blueprint: UiBlueprint,
    tags: &[CustomTagSpec],
    entry: &str,
    store: DataStore,
    environment: EnvironmentScope,
) -> Result<(Box<HostedSurface>, MountedBlueprint)> {
    let mut ui = new_gallery_surface(store);
    let mount = mount_gallery_blueprint(
        id,
        blueprint,
        tags,
        entry,
        &mut ui,
        MountOptions {
            environment,
            ..Default::default()
        },
    )?;
    Ok((ui, mount))
}

fn mount_gallery_blueprint(
    id: SurfaceId,
    blueprint: UiBlueprint,
    tags: &[CustomTagSpec],
    entry: &str,
    ui: &mut HostedSurface,
    mut options: MountOptions,
) -> Result<MountedBlueprint> {
    register_gallery_commands(ui, id);
    let HostedSurface { tree, store, .. } = ui;
    let compiled = blueprint.compile(tags)?;
    options.track_changes = true;
    let mount = compiled.mount(tree, store, entry, options)?;
    ui.root = mount.root();
    Ok(mount)
}

fn register_gallery_commands(ui: &mut HostedSurface, id: SurfaceId) {
    let HostedSurface { tree, store, .. } = ui;
    let open = store.action_interner_mut().intern(PALETTE_OPEN);
    tree.commands_mut()
        .register(CommandDescriptor::new(open, "Open command palette"));
    if id != STUDIO_SURFACE {
        for (name, label) in [(EXPORT_PNG, "Export PNG"), (EXPORT_JPEG, "Export JPEG")] {
            let action = store.action_interner_mut().intern(name);
            tree.commands_mut()
                .register(CommandDescriptor::new(action, label));
        }
    }
    if id != APP_SURFACE {
        let rename = store.action_interner_mut().intern(RENAME_ROW);
        tree.commands_mut().register(
            CommandDescriptor::new(rename, "Rename")
                .with_argument_resolver(|_, context| context.entity().cloned())
                .with_enablement(|_, context, args| {
                    context.tags().iter().any(|tag| tag.0 == "Outliner")
                        && args
                            .or_else(|| context.entity())
                            .and_then(UiValue::as_u64)
                            .is_some()
                }),
        );
    }
}

fn new_gallery_surface(store: DataStore) -> Box<HostedSurface> {
    Box::new(HostedSurface::new(
        UiTree::new(),
        store,
        BaseRuntime::default(),
        NodeId::default(),
    ))
}

fn showcase_fonts(headless: bool) -> TextLayoutCache {
    let mut text = TextLayoutCache::new();
    #[cfg(all(feature = "system-fonts", not(target_arch = "wasm32")))]
    if !headless {
        text = TextLayoutCache::with_system_fonts();
    }
    text.register_font_blob(Blob::new(Arc::new(ttf_noto_sans::REGULAR)));
    for bytes in [
        include_bytes!("../../../../registries/fret-ui-app/fonts/InterVariable.ttf").as_slice(),
        include_bytes!("../../../../registries/fret-ui-app/fonts/JetBrainsMonoVariable.ttf")
            .as_slice(),
    ] {
        text.register_font_blob(Blob::new(Arc::new(bytes)));
    }
    if headless {
        let fonts = text.font_collection_mut();
        let sans = fonts
            .family_id("Noto Sans")
            .expect("bundled gallery sans font");
        let mono: &[u8] =
            include_bytes!("../../../../kits/fret-test/tests/fixtures/FiraMono-subset.ttf");
        let registered = fonts.register_fonts(Blob::new(Arc::new(mono)), None);
        for generic in [GenericFamily::SystemUi, GenericFamily::SansSerif] {
            fonts.set_generic_families(generic, std::iter::once(sans));
        }
        for generic in [GenericFamily::UiMonospace, GenericFamily::Monospace] {
            fonts.set_generic_families(generic, registered.iter().map(|(id, _)| *id).chain([sans]));
        }
    }
    text
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum GalleryTheme {
    Dark,
    Light,
    HighContrast,
}

impl GalleryTheme {
    fn name(self) -> &'static str {
        match self {
            Self::Dark => "dark",
            Self::Light => "light",
            Self::HighContrast => "high-contrast",
        }
    }

    fn system_theme(self) -> Theme {
        match self {
            Self::Light => Theme::Light,
            Self::Dark | Self::HighContrast => Theme::Dark,
        }
    }
}

const SWATCHES: [(&str, [u8; 4]); 4] = [
    ("Cool blue", [76, 154, 255, 255]),
    ("Nara teal", [94, 200, 191, 255]),
    ("Warm amber", [234, 179, 8, 255]),
    ("Coral rose", [244, 63, 94, 255]),
];

struct GalleryApp {
    mounts: BTreeMap<SurfaceId, MountedBlueprint>,
    palette_contexts: BTreeMap<SurfaceId, Arc<CommandContext>>,
    theme: GalleryTheme,
    rtl: bool,
    status: String,
    collections: GalleryCollections,
    settings: SettingsForm,
    toast_viewport: Option<fret_base::ControlId>,
    story_viewports: BTreeMap<SurfaceId, fret_base::ControlId>,
    motion: BTreeMap<SurfaceId, StoryMotion>,
    story_surfaces: BTreeMap<String, SurfaceId>,
    #[cfg(test)]
    errors: Vec<String>,
}

impl GalleryApp {
    fn sync_shared_paths(&mut self, id: SurfaceId, ui: &mut HostedSurface) {
        set_str(&mut ui.store, "showcase.theme", self.theme.name());
        set_str(&mut ui.store, "showcase.status", &self.status);
        if let Some(motion) = self.motion.get(&id) {
            motion.publish(&mut ui.store);
        }
        if let Some(launch) = self.palette_contexts.get(&id) {
            let panel = palette_panel(ui);
            let context = panel
                .and_then(|panel| ui.tree.layer_command_context(panel, launch.seat()))
                .unwrap_or(launch);
            let rows = ui
                .tree
                .commands()
                .iter()
                .filter_map(|command| {
                    let name = ui.store.action_interner().resolve(command.action)?;
                    if name == PALETTE_OPEN {
                        return None;
                    }
                    let availability = if let Some(panel) = panel {
                        ui.tree
                            .evaluate_overlay_command(panel, command.action, context, None)
                    } else {
                        ui.tree.evaluate_command(command.action, context, None)
                    };
                    if availability == CommandAvailability::Hidden {
                        return None;
                    }
                    let shortcut = ui
                        .tree
                        .effective_command_shortcut(command.action, context)
                        .map(|chord| chord.label(ui.tree.shortcut_platform()));
                    Some(record([
                        ("id", u64::from(command.action.0).into()),
                        ("label", text(&command.label)),
                        ("shortcut", text(shortcut.as_deref().unwrap_or(""))),
                        ("detail", UiValue::Null),
                        (
                            "disabled",
                            UiValue::Bool(matches!(
                                availability,
                                CommandAvailability::Disabled { .. }
                            )),
                        ),
                    ]))
                })
                .collect::<Vec<_>>();
            set_list(&mut ui.store, PALETTE_RESULTS_PATH, rows);
        }
    }

    fn dismiss_palette(&mut self, id: SurfaceId, store: &mut DataStore) {
        self.palette_contexts.remove(&id);
        let open = store.path(PALETTE_OPEN_PATH);
        let _ = store.set(open, UiValue::Bool(false));
        set_list(store, PALETTE_RESULTS_PATH, []);
    }

    fn pick_palette_command(
        &mut self,
        id: SurfaceId,
        ui: &mut HostedSurface,
        action: ActionId,
        opening: &CommandContext,
        source: ChangeSource,
    ) {
        if let Some(panel) = palette_panel(ui)
            && ui
                .tree
                .execute_overlay_command(panel, action, opening, None, source)
        {
            self.dismiss_palette(id, &mut ui.store);
        }
    }

    fn set_local(&self, id: SurfaceId, ui: &mut HostedSurface, name: &str, value: UiValue) {
        if let Some(path) = self.local_path(id, ui, name) {
            let _ = ui.store.set(path, value);
        }
    }

    fn local_path(
        &self,
        id: SurfaceId,
        ui: &HostedSurface,
        name: &str,
    ) -> Option<fret_core::PathId> {
        let mount = self.mounts.get(&id)?;
        ["workspace_page", "studio_gallery", "collections_page"]
            .into_iter()
            .filter_map(|key| find_node_by_key(&ui.tree, ui.root, key))
            .find_map(|scope| {
                mount
                    .state_path(Some(scope), name)
                    .or_else(|| mount.module_local_path(&ui.store, scope, name))
            })
            .or_else(|| {
                mount
                    .live_nodes()
                    .find_map(|node| mount.state_path(Some(node), name))
            })
    }

    fn get_local_str<'a>(
        &self,
        id: SurfaceId,
        ui: &'a HostedSurface,
        name: &str,
    ) -> Option<&'a str> {
        ui.store.get(self.local_path(id, ui, name)?)?.as_str()
    }

    fn viewport(&self, id: SurfaceId) -> Option<fret_base::ControlId> {
        if id == APP_SURFACE {
            self.toast_viewport
        } else {
            self.story_viewports.get(&id).copied()
        }
    }

    fn push_toast(
        &self,
        id: SurfaceId,
        ui: &mut HostedSurface,
        message: &str,
        timeout: Option<Duration>,
    ) {
        if let Some(viewport) = self.viewport(id) {
            let _ = ui
                .controls
                .push_toast(&mut ui.tree, viewport, Toast::new(message, timeout));
        }
    }

    fn advance_frame(
        &mut self,
        id: SurfaceId,
        ui: &mut HostedSurface,
        input: SurfaceFrameInput,
    ) -> bool {
        let elapsed = Duration::from_secs_f32(input.delta_seconds.max(0.0));
        if id == APP_SURFACE {
            self.collections.frame(input);
        }
        let playing = self.motion.get_mut(&id).is_some_and(|motion| {
            if motion.playing() {
                let delta = if ui.tree.reduced_motion() {
                    StoryMotion::DURATION_MS
                } else {
                    elapsed.as_secs_f64() * 1000.0
                };
                motion.advance(delta);
            }
            motion.playing()
        });
        playing
            || self.viewport(id).is_some_and(|viewport| {
                ui.controls
                    .toast_presentations(viewport)
                    .any(|entry| matches!(entry.timer, ToastTimer::Running(_)))
            })
    }
}

impl HostApp for GalleryApp {
    fn frame_mounts(&mut self, id: SurfaceId) -> impl Iterator<Item = &mut MountedBlueprint> {
        self.mounts.get_mut(&id).into_iter()
    }

    fn flush_surface_mounts(
        &mut self,
        id: SurfaceId,
        runtime: &mut UiSurfaceRuntime<'_>,
    ) -> std::result::Result<(), BlueprintError> {
        let Some(mount) = self.mounts.get_mut(&id) else {
            return Ok(());
        };
        if id == DUAL_SURFACE {
            self.settings.refresh(runtime.frame.store, mount);
        }
        let mut collection_error = None;
        runtime.flush_with_mount_deltas([&mut *mount], |tree, store, mount, delta| {
            if id == APP_SURFACE
                && let Err(error) = self.collections.apply_delta(tree, store, mount, delta)
            {
                collection_error.get_or_insert(error);
            }
        })?;
        let _ = runtime.controls.take_delta();
        if let Some(error) = collection_error {
            return Err(error);
        }
        if id == APP_SURFACE {
            self.collections
                .sync(runtime, mount)
                .map_err(|error| BlueprintError::new(Default::default(), error.to_string()))?;
            if let Some(input) = self.collections.frame_input() {
                input.layout(runtime.frame.tree, runtime.frame.text);
                runtime.controls.sync_layout(runtime.frame.tree);
            }
        }
        Ok(())
    }

    fn environment(&mut self, _id: SurfaceId, preferences: &mut HostEnvironment) {
        preferences.theme = Some(self.theme.system_theme());
        preferences.high_contrast = self.theme == GalleryTheme::HighContrast;
        preferences.locale = Some(if self.rtl { "ar" } else { "en-US" }.to_owned());
    }

    fn before_frame(
        &mut self,
        id: SurfaceId,
        ui: &mut HostedSurface,
        _gpu: &mut fret_host::session::SharedGpuContext,
        _encoder: &mut wgpu::CommandEncoder,
        input: SurfaceFrameInput,
        _text: &mut TextLayoutCache,
    ) -> FrameRequests {
        let mut requests = FrameRequests::default();
        if self.advance_frame(id, ui, input) {
            requests.redraw = RedrawPolicy::Continuous;
        }
        self.sync_shared_paths(id, ui);
        requests
    }

    fn intercept_input(
        &mut self,
        id: SurfaceId,
        ui: &mut HostedSurface,
        event: &InputEvent,
    ) -> bool {
        if id == APP_SURFACE && self.collections.input_before(&mut ui.tree, event) {
            ui.tree.request_anim_frame(ui.root);
            return true;
        }
        if matches!(event, InputEvent::KeyDown { .. })
            && let Some(focused) = ui
                .tree
                .focused_for_seat(event.explicit_seat().unwrap_or(fret_core::SeatId::PRIMARY))
            && let Some(view) = ui
                .controls
                .control(focused)
                .and_then(|id| ui.controls.tree_view(id))
        {
            let entity = ui
                .tree
                .semantic_node(focused)
                .and_then(|node| node.active_descendant)
                .and_then(|row| view.row_typed_key(row))
                .map(fret_base::RowKey::to_value);
            ui.tree.set_command_entity(focused, entity);
        }
        false
    }

    fn handle_semantic_action(
        &mut self,
        id: SurfaceId,
        ui: &mut HostedSurface,
        request: fret_core::semantics::SemanticActionRequest,
    ) -> bool {
        if id == APP_SURFACE && self.collections.semantic_action(&ui.tree, ui.root, request) {
            ui.tree.request_anim_frame(ui.root);
            return true;
        }
        false
    }

    fn on_actions(
        &mut self,
        id: SurfaceId,
        ui: &mut HostedSurface,
        event: Option<&InputEvent>,
        response: &mut InputResponse,
        clipboard: &mut ClipboardService,
        _text_cache: &mut TextLayoutCache,
    ) -> Vec<HostCommand> {
        let mut commands = Vec::new();
        if id == APP_SURFACE
            && let Some(event) = event
        {
            self.collections
                .input_after(&mut ui.tree, ui.root, event, response);
        }
        for published in ui.take_published_actions() {
            if !published.is_deliverable_in(&ui.tree) {
                continue;
            }
            let action = published.action;
            if let UiAction::SetPath {
                path,
                mode,
                phase: EditPhase::Commit,
                channel: None,
                ..
            } = &action
                && let Some(name @ (OUTLINER_SELECTION | RENDER_QUALITY)) =
                    ui.store.resolve_path(*path)
            {
                let proposed = ui
                    .store
                    .public_value(*path)
                    .and_then(|baseline| mode.apply_to(baseline));
                let selection = if name == OUTLINER_SELECTION {
                    "Scene object selection"
                } else {
                    "Render quality"
                };
                let outcome = proposed
                    .filter(|value| {
                        ui.store.public_value(*path) == Some(value)
                            || ui.store.set(*path, value.clone())
                    })
                    .zip(ui.store.revision(*path))
                    .map_or_else(
                        || {
                            self.status = format!("{selection} was rejected by the host Store");
                            WriteOutcome::Rejected(WriteRejection {
                                code: "gallery.selection.invalid".into(),
                                message: self.status.as_str().into(),
                            })
                        },
                        |(canonical, revision)| WriteOutcome::Accepted {
                            canonical,
                            revision,
                        },
                    );
                if let Some(key) = ui.controls.edit_key_for_action(&action) {
                    ui.controls
                        .acknowledge_write(&mut ui.tree, &mut ui.store, key, outcome);
                }
                continue;
            }
            let UiAction::Trigger {
                action: action_id,
                payload,
                source,
                source_kind,
                seat,
                command_context,
                ..
            } = action
            else {
                continue;
            };
            let Some(name) = ui.store.action_interner().resolve(action_id) else {
                continue;
            };
            let name = name.to_owned();
            let arg = payload.as_ref().and_then(UiValue::as_str).unwrap_or("");
            if let Some(motion) = self.motion.get_mut(&id) {
                motion.apply_action(&name, arg);
            }
            match name.as_str() {
                story if story.starts_with(OPEN_STORY) => {
                    if let Some(&target) = self.story_surfaces.get(story) {
                        commands.push(HostCommand::Show(target));
                        commands.push(HostCommand::Redraw(target));
                    }
                }
                "showcase.view" => {
                    let target = match arg {
                        "studio" => STUDIO_SURFACE,
                        "dual" => DUAL_SURFACE,
                        _ => APP_SURFACE,
                    };
                    self.status = format!("Switched view -> {arg}");
                    commands.push(HostCommand::Show(target));
                    commands.push(HostCommand::Redraw(target));
                }
                "showcase.theme" => {
                    self.theme = match arg {
                        "light" => GalleryTheme::Light,
                        "high-contrast" => GalleryTheme::HighContrast,
                        _ => GalleryTheme::Dark,
                    };
                    self.status = format!("Theme -> {}", self.theme.name());
                    commands.extend(self.mounts.keys().copied().map(HostCommand::Redraw));
                }
                "showcase.dir" => {
                    self.rtl = !self.rtl;
                    self.status = format!("Direction -> {}", if self.rtl { "RTL" } else { "LTR" });
                    commands.push(HostCommand::Redraw(id));
                }
                "gallery.export" => {
                    self.set_local(id, ui, "export_open", true.into());
                    self.status = "Opened Export Dialog".into();
                }
                "gallery.export.cancel" => {
                    self.set_local(id, ui, "export_open", false.into());
                    self.status = "Export Dialog cancelled".into();
                }
                "gallery.export.confirm" => {
                    self.set_local(id, ui, "export_open", false.into());
                    self.push_toast(id, ui, "Export prepared.", Some(Duration::from_secs(5)));
                    self.status = "Export confirmed".into();
                }
                "gallery.password.submit" => {
                    let submitted = ui
                        .tree
                        .parent(source)
                        .zip(self.mounts.get(&id))
                        .and_then(|(frame, mount)| {
                            ui.tree
                                .children(frame)
                                .iter()
                                .copied()
                                .find(|&child| mount.part(child) == Some("input"))
                        })
                        .and_then(|input| ui.tree.text_edit(input))
                        .is_some_and(|editor| !editor.draft().is_empty());
                    self.status = if submitted {
                        "Password submitted"
                    } else {
                        "Enter a preview password"
                    }
                    .into();
                }
                "gallery.confirm.open" => self.set_local(id, ui, "confirm_open", true.into()),
                "gallery.confirm.cancel" => self.set_local(id, ui, "confirm_open", false.into()),
                "gallery.confirm.apply" => {
                    self.set_local(id, ui, "confirm_open", false.into());
                    self.set_local(id, ui, "workspace_notes", "".into());
                    self.status = "Review notes cleared".into();
                }
                "gallery.menu.select" => {
                    if let Some(key) = payload.as_ref().and_then(UiValue::as_u64) {
                        let selection = ui.store.path(MENU_SELECTION);
                        let _ = ui.store.set(selection, key.into());
                        self.status = format!("Menu action: {key}");
                    }
                }
                "gallery.apply" => {
                    self.status = "Applied workspace settings".into();
                    self.push_toast(id, ui, "Settings applied.", Some(Duration::from_secs(5)));
                }
                "gallery.toast.preview" => {
                    self.push_toast(
                        id,
                        ui,
                        "Preview profile verified.",
                        Some(Duration::from_secs(5)),
                    );
                }
                "gallery.motion.sample"
                | "gallery.motion.play"
                | "gallery.motion.reverse"
                | "gallery.motion.step" => {}
                PALETTE_OPEN => {
                    let opening = command_context.or_else(|| {
                        ui.tree
                            .capture_command_context(ui.root, seat, Some(source))
                            .map(Arc::new)
                    });
                    if let Some(context) = opening
                        && context.surface() == ui.root
                        && let Entry::Vacant(entry) = self.palette_contexts.entry(id)
                        && let Some(panel) = ui.tree.find_by_key(ui.root, "command_palette_panel")
                        && ui
                            .tree
                            .set_next_layer_command_context(panel, Arc::clone(&context))
                    {
                        entry.insert(context);
                        let open = ui.store.path(PALETTE_OPEN_PATH);
                        let _ = ui.store.set(open, UiValue::Bool(true));
                    }
                }
                "showcase.palette.dismiss" => {
                    self.dismiss_palette(id, &mut ui.store);
                }
                "showcase.palette.pick" => {
                    let opening =
                        command_context.or_else(|| self.palette_contexts.get(&id).cloned());
                    if let Some(action) = payload
                        .as_ref()
                        .and_then(UiValue::as_u64)
                        .and_then(|id| u32::try_from(id).ok())
                        .map(ActionId)
                        && let Some(opening) = opening
                    {
                        self.pick_palette_command(id, ui, action, &opening, source_kind);
                    }
                }
                "fret-ui-app.command.execute" => {
                    if let Some(context) = ui.tree.capture_command_context(ui.root, seat, None) {
                        let action = ui.store.action_interner_mut().intern(arg);
                        let _ = ui.tree.execute_command(action, &context, None, source_kind);
                    }
                }
                EXPORT_PNG => self.status = "Export PNG requested".into(),
                EXPORT_JPEG => self.status = "Export JPEG requested".into(),
                RENAME_ROW => {
                    if let Some(key) = payload.as_ref().and_then(UiValue::as_u64) {
                        self.status = format!("Rename requested for scene object {key}");
                    }
                }
                "preview.settings.open"
                | "preview.settings.reload"
                | "preview.settings.close"
                | "preview.settings.save"
                | "preview.settings.undo" => {
                    if let Some(mount) = self
                        .mounts
                        .get(&DUAL_SURFACE)
                        .filter(|_| id == DUAL_SURFACE)
                    {
                        match name.as_str() {
                            "preview.settings.open" | "preview.settings.reload" => {
                                self.settings.open(&mut ui.store, mount)
                            }
                            "preview.settings.close" => self.settings.close(&mut ui.store, mount),
                            "preview.settings.save" => {
                                if self.settings.save(&mut ui.store, mount) {
                                    self.status = "Saved project settings".into();
                                }
                            }
                            "preview.settings.undo" => {
                                if self.settings.undo(&mut ui.store) {
                                    self.status = "Undid project settings change".into();
                                }
                            }
                            _ => unreachable!(),
                        }
                    }
                }
                "fret-ui-studio.property.reset" => {
                    self.set_local(id, ui, "studio_exposure", UiValue::F64(0.80));
                    self.status = format!("Reset {arg} -> 0.80 EV");
                }
                "fret-ui-studio.property.keyframe" => {
                    self.status = format!("Toggled keyframe on {arg}");
                }
                "fret-ui-studio.property.copy" => {
                    let copied = clipboard.set_text("camera.fret").is_ok();
                    self.status = if copied {
                        "Copied 'camera.fret' to OS clipboard".into()
                    } else {
                        "Copy requested for 'camera.fret'".into()
                    };
                }
                "fret-ui-studio.color.edit" => {
                    let index = ui
                        .store
                        .find_path("gallery.tint_label")
                        .and_then(|path| ui.store.get(path))
                        .and_then(UiValue::as_str)
                        .and_then(|label| SWATCHES.iter().position(|(swatch, _)| *swatch == label))
                        .unwrap_or(0);
                    let (label, [r, g, b, a]) = SWATCHES[(index + 1) % SWATCHES.len()];
                    let swatch_path = ui.store.path("gallery.tint");
                    let _ = ui
                        .store
                        .set(swatch_path, UiValue::Color(Color::from_srgb8(r, g, b, a)));
                    set_str(&mut ui.store, "gallery.tint_label", label);
                    self.status = format!("Tint -> {label}");
                }
                "fret-ui-studio.asset.choose" => {
                    self.status = format!("Asset picker clicked: {arg}");
                }
                "fret-ui-studio.tools.activate" => {
                    if let Some(tool) = payload.as_ref().and_then(UiValue::as_u64) {
                        let path = ui.store.path("gallery.active_tool");
                        let _ = ui.store.set(path, tool.into());
                        self.status = format!("Active tool -> {tool}");
                    }
                }
                "fret-ui-studio.assets.select" => {
                    if let Some(asset) = payload.as_ref().and_then(UiValue::as_u64) {
                        self.status = format!("Selected asset: {asset}");
                    }
                }
                "fret-ui-studio.dock.close" => {
                    self.status = format!("Close requested for tab: {arg} (kept open in showcase)");
                }
                "fret-ui-studio.console.clear" => {
                    let count = ui
                        .store
                        .find_path("gallery.log_count")
                        .and_then(|path| ui.store.get(path))
                        .and_then(UiValue::as_str);
                    if count != Some("000") {
                        set_list(&mut ui.store, "gallery.log", []);
                        set_str(&mut ui.store, "gallery.log_count", "000");
                        self.status = "Cleared Diagnostics log (click again to restore)".into();
                    } else {
                        set_list(&mut ui.store, "gallery.log", StoryFixture::log_rows());
                        set_str(&mut ui.store, "gallery.log_count", "003");
                        self.status = "Restored Diagnostics log".into();
                    }
                }
                other => {
                    self.status = if arg.is_empty() {
                        format!("Action: {other}")
                    } else {
                        format!("Action: {other} ({arg})")
                    };
                }
            }
        }
        self.sync_shared_paths(id, ui);
        commands
    }

    fn on_error(&mut self, _window: HostWindowId, error: &str) {
        #[cfg(test)]
        self.errors.push(error.to_owned());
        eprintln!("Fret gallery error: {error}");
    }
}

fn build_all() -> Result<(Box<GalleryApp>, GallerySurfaces)> {
    let (mounts, surfaces) = build_showcases()?;
    Ok((gallery_app(mounts, &surfaces)?, surfaces))
}

fn build_showcases() -> Result<(BTreeMap<SurfaceId, MountedBlueprint>, GallerySurfaces)> {
    let app_blueprint = package::compile(
        "app_showcase.fret",
        &[
            ("app_showcase.fret", APP_SHOWCASE),
            ("chrome.fret", GALLERY_CHROME),
        ],
        &[("app", "fret-ui-app")],
    )?;
    let blueprint = package::compile(
        "showcase.fret",
        &[
            ("showcase.fret", SHOWCASE),
            ("chrome.fret", GALLERY_CHROME),
            ("outliner_row.fret", OUTLINER_ROW),
        ],
        REGISTRIES,
    )?;
    let tags = custom_tags();
    let mut mounts = BTreeMap::new();
    let mut surfaces = Vec::with_capacity(3);
    for (id, blueprint) in [
        (APP_SURFACE, app_blueprint),
        (STUDIO_SURFACE, blueprint.clone()),
        (DUAL_SURFACE, blueprint),
    ] {
        surfaces.push(mount_showcase(id, blueprint, &tags, &mut mounts)?);
    }
    Ok((
        mounts,
        surfaces.try_into().expect("three showcase surfaces"),
    ))
}

fn gallery_app(
    mounts: BTreeMap<SurfaceId, MountedBlueprint>,
    surfaces: &GallerySurfaces,
) -> Result<Box<GalleryApp>> {
    let app_mount = &mounts[&APP_SURFACE];
    let toast_viewport = app_mount
        .live_nodes()
        .find(|&node| app_mount.tag(node) == Some("toast_viewport"))
        .and_then(|node| surfaces[0].1.controls.control(node))
        .ok_or("App gallery is missing its toast viewport")?;
    Ok(Box::new(GalleryApp {
        mounts,
        palette_contexts: BTreeMap::new(),
        theme: GalleryTheme::Dark,
        rtl: false,
        status: "Interactive showcase - click any control or switch view/theme/RTL".into(),
        collections: GalleryCollections::default(),
        settings: SettingsForm::default(),
        toast_viewport: Some(toast_viewport),
        story_viewports: BTreeMap::new(),
        motion: BTreeMap::from([(APP_SURFACE, StoryMotion::default())]),
        story_surfaces: BTreeMap::new(),
        #[cfg(test)]
        errors: Vec::new(),
    }))
}

fn mount_story(
    id: SurfaceId,
    story: &stories::Story,
) -> Result<(Box<HostedSurface>, MountedBlueprint)> {
    let studio_workspace = story.header.fixture == Some(StoryFixture::StudioWorkspace);
    let blueprint = compile_story(story, studio_workspace)?;
    let mut ui = story_surface(story)?;
    let viewport = fret_core::layout::ViewportMetrics::new(story.header.viewport.map(|n| n as f32));
    let mut environment = SurfaceEnvironment::new(viewport, 1.0, 1.0);
    environment.color_scheme = Some(ColorScheme::Dark);
    let input_roles = if story.header.id == "game.hud-kit-suite" {
        vec![("player_two".into(), fret_core::SeatId(1))]
    } else {
        Vec::new()
    };
    let mount = mount_gallery_blueprint(
        id,
        blueprint,
        &custom_tags(),
        "Showcase",
        &mut ui,
        MountOptions {
            environment: EnvironmentScope::Initial(environment),
            input_roles,
            ..Default::default()
        },
    )?;
    ui.controls.attach(&mut ui.tree, &mut ui.store, &mount)?;
    if studio_workspace {
        attach_outliner_rows(&mut ui, &mount)?;
    }
    Ok((ui, mount))
}

fn compile_story(story: &stories::Story, studio_workspace: bool) -> Result<UiBlueprint> {
    let (content, row_export) = if studio_workspace {
        (
            "Story()",
            r#"export import { GalleryOutlinerRow } from "./outliner_row.fret""#,
        )
    } else {
        (r#"scroll_view(w: .fill, h: 1fr, axis: .y) { Story() }"#, "")
    };
    let shell = format!(
        r#"@fret(1)
import {{ Story }} from {:?}
import {{ ShowcaseBar, current_theme }} from "./chrome.fret"
import {{ AppTokens, ToastViewport }} from "@fret_ui/app"
import {{ GalleryCommandPalette }} from "@fret_ui/stories/app/_command_palette.fret"
import {{ dark as app_dark, light as app_light, high_contrast as app_high_contrast }} from "@fret_ui/app"
import {{ studio_dark, studio_light, studio_high_contrast }} from "@fret_ui/studio"
{row_export}

export component Showcase() {{
    col(w: 100vw, h: 100vh) @theme(apply: [
        current_theme == "light" ? app_light : current_theme == "high-contrast" ? app_high_contrast : app_dark,
        current_theme == "light" ? studio_light : current_theme == "high-contrast" ? studio_high_contrast : studio_dark,
    ]) {{
        ShowcaseBar(view: "story")
        col(key: "story_stage", w: .fill, h: 1fr, bg: $AppTokens.surface.base) {{ {content} }}
        GalleryCommandPalette()
        ToastViewport()
    }}
}}
"#,
        story.uri.as_str(),
    );
    package::compile(
        "story.fret",
        &[
            ("story.fret", &shell),
            ("chrome.fret", GALLERY_CHROME),
            ("outliner_row.fret", OUTLINER_ROW),
        ],
        REGISTRIES,
    )
}

fn story_surface(story: &stories::Story) -> Result<Box<HostedSurface>> {
    let mut store = DataStore::new();
    seed_showcase_chrome(&mut store);
    story.seed(&mut store)?;
    Ok(new_gallery_surface(store))
}

fn attach_outliner_rows(ui: &mut HostedSurface, mount: &MountedBlueprint) -> Result<()> {
    let control = mount
        .live_nodes()
        .find(|&node| mount.tag(node) == Some("tree_view"))
        .and_then(|node| ui.controls.control(node))
        .ok_or("Studio workspace is missing its TreeView")?;
    let outline = ui.controls.state(control).unwrap().node();
    ui.tree
        .set_key_context(outline, Some(fret_core::ContextTag("Outliner".into())));
    ui.controls.set_tree_view_rows_by_key(
        &mut ui.tree,
        &mut ui.store,
        control,
        StoryFixture::outliner_rows(),
    )?;
    ui.controls.set_tree_view_skin(
        &mut ui.tree,
        &mut ui.store,
        mount,
        control,
        TreeViewSkin::new(Arc::clone(mount.module()), "GalleryOutlinerRow", 32).with_overscan(2),
    )?;
    Ok(())
}

fn mount_story_catalog(
    app: &mut GalleryApp,
    showcases: &mut GallerySurfaces,
    catalog: &StoryCatalog,
) -> Result<Vec<GallerySurface>> {
    let mut views = Vec::new();
    let mut commands = Vec::new();
    for (index, story) in catalog.iter().enumerate() {
        let id = SurfaceId(4 + u64::try_from(index)?);
        let (ui, mount) = mount_story(id, story).map_err(|error| {
            format!(
                "story `{}` ({}): {error}",
                story.header.id,
                story.uri.as_str()
            )
        })?;
        let action = format!("{OPEN_STORY}{}", story.header.id);
        let label = format!("Open story: {}", story.header.title);
        commands.push((action.clone(), label));
        app.story_surfaces.insert(action, id);
        if story.header.fixture == Some(StoryFixture::AppCraft) {
            app.motion.insert(id, StoryMotion::default());
        }
        if let Some(viewport) = mount
            .live_nodes()
            .find(|&node| mount.tag(node) == Some("toast_viewport"))
            .and_then(|node| ui.controls.control(node))
        {
            app.story_viewports.insert(id, viewport);
        }
        app.mounts.insert(id, mount);
        views.push((id, ui));
    }
    for (_, ui) in showcases.iter_mut().chain(&mut views) {
        for (name, label) in &commands {
            let action = ui.store.action_interner_mut().intern(name);
            ui.tree
                .commands_mut()
                .register(CommandDescriptor::new(action, label.as_str()));
        }
    }
    Ok(views)
}

struct HeadlessGallery {
    app: Box<GalleryApp>,
    text_cache: Box<TextLayoutCache>,
    frame_times: BTreeMap<SurfaceId, Instant>,
}

impl HeadlessGallery {
    fn new() -> Result<(Self, GallerySurfaces)> {
        let (app, surfaces) = build_all()?;
        let gallery = Self {
            app,
            text_cache: headless_fonts(),
            frame_times: BTreeMap::new(),
        };
        Ok((gallery, surfaces))
    }

    fn settle_input(
        &mut self,
        id: SurfaceId,
        ui: &mut HostedSurface,
        event: Option<&InputEvent>,
        response: &mut InputResponse,
    ) -> Vec<HostCommand> {
        ui.settle_input_with_app(
            self.app.as_mut(),
            &mut ClipboardService::default(),
            (HostWindowId::PRIMARY, id),
            event,
            response,
            &mut self.text_cache,
        )
    }
}

fn headless_fonts() -> Box<TextLayoutCache> {
    Box::new(showcase_fonts(true))
}

fn render_png(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    renderer: &mut fret_wgpu::WgpuUiRenderer,
    ui: &HostedSurface,
    text_cache: &TextLayoutCache,
    screen: UiSurface,
    out_path: &Path,
) -> Result<(fret_wgpu::FrameStats, usize)> {
    let missing_glyphs = ui
        .draw_list()
        .glyphs()
        .iter()
        .filter(|glyph| glyph.key.glyph_id == 0)
        .count();
    let (logical_w, logical_h) = screen.logical_size();
    let scale = screen.scale_factor();
    let width = (logical_w * scale).round() as u32;
    let height = (logical_h * scale).round() as u32;
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("Gallery headless output"),
        size: wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: HEADLESS_TARGET.color_format(),
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let view = texture.create_view(&Default::default());
    let mut pass = renderer.create_pass_state();
    pass.set_glyph_display_transfer(fret_render::ColorTransfer::Srgb);
    let stats = renderer.prepare_with_resolver(
        &mut pass,
        queue,
        ui.draw_list(),
        HEADLESS_TARGET,
        screen,
        text_cache,
    )?;
    if stats.draw_calls == 0 {
        return Err(format!("rendered zero draw calls for {}", out_path.display()).into());
    }
    let mut encoder = device.create_command_encoder(&Default::default());
    renderer.prepare_layers(
        &mut pass,
        &mut encoder,
        [width, height],
        fret_wgpu::BackdropSource::Clear(wgpu::Color::BLACK),
    )?;
    {
        let mut rpass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &view,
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
            &pass,
            &mut fret_wgpu::UiRenderPass::new(&mut rpass, [width, height]),
        )?;
    }
    let stride = (width * 4).div_ceil(wgpu::COPY_BYTES_PER_ROW_ALIGNMENT)
        * wgpu::COPY_BYTES_PER_ROW_ALIGNMENT;
    let buffer = device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("Gallery readback"),
        size: u64::from(stride) * u64::from(height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(stride),
                rows_per_image: None,
            },
        },
        texture.size(),
    );
    let submission = queue.submit([encoder.finish()]);
    let (tx, rx) = std::sync::mpsc::channel();
    buffer.map_async(wgpu::MapMode::Read, .., move |res| {
        let _ = tx.send(res);
    });
    device.poll(wgpu::PollType::Wait {
        submission_index: Some(submission),
        timeout: Some(std::time::Duration::from_secs(10)),
    })?;
    rx.recv_timeout(std::time::Duration::from_secs(10))??;
    let mapping = buffer.get_mapped_range(..)?;
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for row in mapping.chunks_exact(stride as usize) {
        pixels.extend_from_slice(&row[..(width * 4) as usize]);
    }
    drop(mapping);
    if let Some(parent) = out_path.parent() {
        fs::create_dir_all(parent)?;
    }
    let file = fs::File::create(out_path)?;
    let mut png_encoder = png::Encoder::new(std::io::BufWriter::new(file), width, height);
    png_encoder.set_color(png::ColorType::Rgba);
    png_encoder.set_depth(png::BitDepth::Eight);
    let mut writer = png_encoder.write_header()?;
    writer.write_image_data(&pixels)?;
    Ok((stats, missing_glyphs))
}

fn find_nodes_by_key(tree: &UiTree, root: fret_core::NodeId, key: &str) -> Vec<fret_core::NodeId> {
    let mut found = Vec::new();
    let mut stack = vec![root];
    while let Some(node) = stack.pop() {
        if tree.key(node) == Some(key) {
            found.push(node);
        }
        let children = tree.children(node);
        for &child in children.iter().rev() {
            stack.push(child);
        }
    }
    found
}

fn find_node_by_key(
    tree: &UiTree,
    root: fret_core::NodeId,
    key: &str,
) -> Option<fret_core::NodeId> {
    find_nodes_by_key(tree, root, key).into_iter().next()
}

fn click_node(
    gallery: &mut HeadlessGallery,
    id: SurfaceId,
    ui: &mut HostedSurface,
    node: fret_core::NodeId,
    screen: UiSurface,
) -> Result<(Vec<HostCommand>, String)> {
    let input = headless_frame_input(ui.root, screen);
    let press = PointerPhase::Down(PointerButton::Primary);
    ui.prepare_input_layout(
        id,
        &press.at(PointerId::Mouse, [0.0; 2]),
        input,
        &mut gallery.text_cache,
        gallery.app.as_mut(),
    )?;
    let rect = ui
        .tree
        .visual_bounds(node)
        .ok_or_else(|| format!("node {node:?} has no bounds"))?;
    let point = [rect.x + rect.width * 0.5, rect.y + rect.height * 0.5];
    let (_, mut commands) =
        dispatch_gallery_event(gallery, id, ui, press.at(PointerId::Mouse, point));
    let release = PointerPhase::Up(PointerButton::Primary).at(PointerId::Mouse, point);
    ui.prepare_input_layout(
        id,
        &release,
        input,
        &mut gallery.text_cache,
        gallery.app.as_mut(),
    )?;
    commands.extend(dispatch_gallery_event(gallery, id, ui, release).1);
    Ok((commands, gallery.app.status.clone()))
}

fn dispatch_gallery_event(
    gallery: &mut HeadlessGallery,
    id: SurfaceId,
    ui: &mut HostedSurface,
    event: InputEvent,
) -> (InputResponse, Vec<HostCommand>) {
    if gallery.app.intercept_input(id, ui, &event) {
        return (
            InputResponse {
                consumed: true,
                ..Default::default()
            },
            Vec::new(),
        );
    }
    let mut response = ui.controls.dispatch(
        &mut ui.tree,
        &mut ui.store,
        ui.root,
        event.clone(),
        Default::default(),
    );
    let commands = gallery.settle_input(id, ui, Some(&event), &mut response);
    (response, commands)
}

fn headless_frame_input(root: NodeId, screen: UiSurface) -> SurfaceFrameInput {
    SurfaceFrameInput::new(
        root,
        fret_core::layout::ViewportMetrics::new(screen.logical_size().into()),
        screen.scale_factor(),
        0.0,
    )
    .for_surface(screen)
}

fn prepare_headless_frame(
    app: &mut GalleryApp,
    id: SurfaceId,
    ui: &mut HostedSurface,
    input: SurfaceFrameInput,
) {
    let scheme = match app.theme.system_theme() {
        Theme::Dark => ColorScheme::Dark,
        Theme::Light => ColorScheme::Light,
    };
    let scale = input.render_surface().scale_factor();
    let mut environment = SurfaceEnvironment::new(input.viewport, scale, scale);
    environment.color_scheme = Some(scheme);
    environment.high_contrast = app.theme == GalleryTheme::HighContrast;
    ui.store
        .set_surface_environment(&ui.tree, ui.root, environment);
    ui.store.set_system_locale(
        Some(if app.rtl { "ar" } else { "en-US" }),
        if app.rtl {
            fret_core::layout::Direction::Rtl
        } else {
            fret_core::layout::Direction::Ltr
        },
    );
    app.advance_frame(id, ui, input);
    app.sync_shared_paths(id, ui);
}

fn step_headless(
    gallery: &mut HeadlessGallery,
    id: SurfaceId,
    ui: &mut HostedSurface,
    screen: UiSurface,
) -> Result<()> {
    let mut input = headless_frame_input(ui.root, screen);
    // The first frame places overlays. The next advances their motion and dwell together.
    for elapsed in [Duration::ZERO, Duration::from_millis(200)] {
        let now = gallery.frame_times.entry(id).or_insert_with(Instant::now);
        *now += elapsed;
        let now = *now;
        input.delta_seconds = elapsed.as_secs_f32();
        prepare_headless_frame(&mut gallery.app, id, ui, input);
        if ui.store.has_pending_publication(&ui.tree) {
            let mut response = InputResponse::default();
            gallery.settle_input(id, ui, None, &mut response);
            if response.suppressed {
                return Err("Gallery frame failed to publish pending effects".into());
            }
        }
        ui.step_with_app_at(
            id,
            input,
            now,
            &mut gallery.text_cache,
            gallery.app.as_mut(),
        )?;
    }
    Ok(())
}

fn run_headless(dump_dir: Option<PathBuf>) -> Result<()> {
    let (mut gallery, mut surfaces) = HeadlessGallery::new()?;
    verify_headless(&mut gallery, &mut surfaces, dump_dir)
}

fn verify_headless(
    gallery: &mut HeadlessGallery,
    surfaces: &mut GallerySurfaces,
    dump_dir: Option<PathBuf>,
) -> Result<()> {
    let instance = wgpu::Instance::default();
    let adapter = pollster::block_on(instance.request_adapter(&Default::default()))?;
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default()))?;
    let mut renderer = fret_wgpu::WgpuUiRenderer::new(&device, &adapter)?;
    let screen = UiSurface::Offscreen {
        width: WINDOW_SIZE[0] as f32,
        height: WINDOW_SIZE[1] as f32,
        scale_factor: 1.0,
    };
    for (id, ui) in &mut *surfaces {
        let surface_name = match *id {
            APP_SURFACE => "app",
            STUDIO_SURFACE => "studio",
            DUAL_SURFACE => "dual",
            _ => "other",
        };
        let cases = [
            ("dark", GalleryTheme::Dark, false),
            ("light", GalleryTheme::Light, false),
            ("hc", GalleryTheme::HighContrast, false),
            ("rtl", GalleryTheme::Dark, true),
        ];
        for (variant, theme, rtl) in cases {
            gallery.app.theme = theme;
            gallery.app.rtl = rtl;
            step_headless(gallery, *id, ui, screen)?;
            let root_box = find_node_by_key(&ui.tree, ui.root, "showcase_root")
                .ok_or("missing showcase-root node")?;
            let bounds = ui
                .tree
                .bounds(root_box)
                .ok_or("showcase-root has no laid-out bounds")?;
            if (bounds.width - WINDOW_SIZE[0] as f32).abs() > 1.0
                || (bounds.height - WINDOW_SIZE[1] as f32).abs() > 1.0
            {
                return Err(format!(
                    "{surface_name}-{variant} collapsed showcase-root bounds: {bounds:?}"
                )
                .into());
            }
            let missing_glyphs = ui
                .draw_list()
                .glyphs()
                .iter()
                .filter(|glyph| glyph.key.glyph_id == 0)
                .count();
            if missing_glyphs != 0 {
                return Err(format!(
                    "{surface_name}-{variant} rendered {missing_glyphs} missing glyphs"
                )
                .into());
            }
            if let Some(dir) = &dump_dir {
                let path = dir.join(format!("{surface_name}-{variant}.png"));
                let (stats, _) = render_png(
                    &device,
                    &queue,
                    &mut renderer,
                    ui,
                    gallery.text_cache.as_ref(),
                    screen,
                    &path,
                )?;
                eprintln!(
                    "dumped {} (draws={}, missing_glyphs={missing_glyphs})",
                    path.display(),
                    stats.draw_calls
                );
            } else {
                let mut pass = renderer.create_pass_state();
                let stats = renderer.prepare_with_resolver(
                    &mut pass,
                    &queue,
                    ui.draw_list(),
                    HEADLESS_TARGET,
                    screen,
                    gallery.text_cache.as_ref(),
                )?;
                if stats.draw_calls == 0 {
                    return Err(format!("surface {id:?} rendered zero draw calls").into());
                }
            }
        }
    }
    gallery.app.theme = GalleryTheme::Dark;
    gallery.app.rtl = false;
    let catalog = StoryCatalog::discover()?;
    let stories = mount_story_catalog(&mut gallery.app, surfaces, &catalog)?;
    for ((id, mut ui), story) in stories.into_iter().zip(catalog.iter()) {
        let [width, height] = story.header.viewport;
        let screen = UiSurface::Offscreen {
            width: width as f32,
            height: height as f32,
            scale_factor: 1.0,
        };
        step_headless(gallery, id, &mut ui, screen)?;
        if let Some(directory) = &dump_dir {
            render_png(
                &device,
                &queue,
                &mut renderer,
                &ui,
                &gallery.text_cache,
                screen,
                &directory.join(format!(
                    "story-{}.png",
                    story.uri.rel_path().replace('/', "-")
                )),
            )?;
        }
    }
    // Verify HiDPI 2x rendering on App Dark (matches macOS Retina displays).
    {
        let (id, ui) = &mut surfaces[0];
        let screen_2x = UiSurface::Offscreen {
            width: WINDOW_SIZE[0] as f32,
            height: WINDOW_SIZE[1] as f32,
            scale_factor: 2.0,
        };
        step_headless(gallery, *id, ui, screen_2x)?;
        if let Some(dir) = &dump_dir {
            let path = dir.join("app-dark-2x.png");
            let (stats, missing) = render_png(
                &device,
                &queue,
                &mut renderer,
                ui,
                &gallery.text_cache,
                screen_2x,
                &path,
            )?;
            if missing != 0 {
                return Err(format!("app-dark-2x rendered {missing} missing glyphs").into());
            }
            eprintln!("dumped {} (draws={})", path.display(), stats.draw_calls);
        }
        // Reset back to 1x for interactive checks.
        step_headless(gallery, *id, ui, screen)?;
        // 1. Open & close Export Dialog
        let trigger = verification::by_label(ui, "Export project…")?;
        click_node(gallery, *id, ui, trigger, screen)?;
        step_headless(gallery, *id, ui, screen)?;
        if ui.tree.layers().paint_order().count() != 1 {
            return Err("App dialog-trigger did not open modal layer".into());
        }
        if let Some(dir) = &dump_dir {
            render_png(
                &device,
                &queue,
                &mut renderer,
                ui,
                &gallery.text_cache,
                screen,
                &dir.join("app-dialog-open.png"),
            )?;
        }
        let cancel = verification::descendant_with_label(
            ui,
            verification::part(ui, trigger, "content")?,
            "Cancel",
        )?;
        click_node(gallery, *id, ui, cancel, screen)?;
        step_headless(gallery, *id, ui, screen)?;
        if ui.tree.layers().paint_order().count() != 0 {
            return Err("App dialog-cancel did not close modal layer".into());
        }
        select_page(gallery, ui, screen, "Craft")?;
        if let Some(dir) = &dump_dir {
            render_png(
                &device,
                &queue,
                &mut renderer,
                ui,
                &gallery.text_cache,
                screen,
                &dir.join("app-craft-dark.png"),
            )?;
        }
        // 2. Open & dismiss Popover
        let trigger = verification::by_label(ui, "Draft details")?;
        click_node(gallery, *id, ui, trigger, screen)?;
        step_headless(gallery, *id, ui, screen)?;
        if ui.tree.layers().paint_order().count() != 1 {
            return Err("App popover-trigger did not open popover layer".into());
        }
        if let Some(dir) = &dump_dir {
            render_png(
                &device,
                &queue,
                &mut renderer,
                ui,
                &gallery.text_cache,
                screen,
                &dir.join("app-popover-open.png"),
            )?;
        }
        click_node(gallery, *id, ui, trigger, screen)?;
        step_headless(gallery, *id, ui, screen)?;
        // 3. Open & dismiss Menu (verify dark shadow fix!)
        let trigger = verification::by_label(ui, "Actions")?;
        click_node(gallery, *id, ui, trigger, screen)?;
        step_headless(gallery, *id, ui, screen)?;
        if ui.tree.layers().paint_order().count() != 1 {
            return Err("App menu-trigger did not open menu layer".into());
        }
        if let Some(dir) = &dump_dir {
            render_png(
                &device,
                &queue,
                &mut renderer,
                ui,
                &gallery.text_cache,
                screen,
                &dir.join("app-menu-open.png"),
            )?;
        }
        click_node(gallery, *id, ui, trigger, screen)?;
        step_headless(gallery, *id, ui, screen)?;
        select_page(gallery, ui, screen, "Workspace")?;
        // 4. Open Select dropdown
        let trigger = verification::by_role_label(ui, SemanticsRole::ComboBox, "Quality")?;
        click_node(gallery, *id, ui, trigger, screen)?;
        step_headless(gallery, *id, ui, screen)?;
        if ui.tree.layers().paint_order().count() != 1 {
            return Err("App select-trigger did not open select layer".into());
        }
        if let Some(dir) = &dump_dir {
            render_png(
                &device,
                &queue,
                &mut renderer,
                ui,
                &gallery.text_cache,
                screen,
                &dir.join("app-select-open.png"),
            )?;
        }
        dispatch_gallery_event(gallery, *id, ui, gallery_key(fret_core::KeyCode::Escape));
        step_headless(gallery, *id, ui, screen)?;
        select_page(gallery, ui, screen, "Craft")?;
        // 5. Toggle Accordion second section ("Output")
        let metadata = verification::by_label(ui, "Output")?;
        let _ = ui.tree.scroll_into_view(ui.root, metadata);
        click_node(gallery, *id, ui, metadata, screen)?;
        step_headless(gallery, *id, ui, screen)?;
        let expanded = gallery
            .app
            .local_path(*id, ui, "expanded")
            .ok_or("missing accordion state")?;
        assert_eq!(ui.store.get(expanded), Some(&2u64.into()));
        let scroll = verification::by_role_label(
            ui,
            fret_core::semantics::SemanticsRole::ScrollView,
            "Component gallery",
        )?;
        let _ = ui.tree.set_scroll_offset(scroll, [0.0; 2]);
        verification::scroll_page(gallery, ui, screen)?;
        step_headless(gallery, *id, ui, screen)?;
        if let Some(dir) = &dump_dir {
            for (name, theme) in [
                ("app-dark-scrolled.png", GalleryTheme::Dark),
                ("app-light-scrolled.png", GalleryTheme::Light),
            ] {
                gallery.app.theme = theme;
                step_headless(gallery, *id, ui, screen)?;
                render_png(
                    &device,
                    &queue,
                    &mut renderer,
                    ui,
                    &gallery.text_cache,
                    screen,
                    &dir.join(name),
                )?;
            }
        }
        assert!(ui.tree.set_scroll_offset(scroll, [0.0; 2]));
        gallery.app.theme = GalleryTheme::Dark;
        step_headless(gallery, *id, ui, screen)?;
        select_page(gallery, ui, screen, "Collections")?;
        if let Some(dir) = &dump_dir {
            render_png(
                &device,
                &queue,
                &mut renderer,
                ui,
                &gallery.text_cache,
                screen,
                &dir.join("app-data-dark.png"),
            )?;
        }
        select_page(gallery, ui, screen, "Workspace")?;
        verify_staples(gallery, ui, screen)?;
    }
    {
        let (id, ui) = &mut surfaces[1];
        verify_studio_asset_selection(gallery, *id, ui, screen)?;
    }
    // Verify Dual Coexistence: topbar is immediately clickable (no modal trap) AND modal opens cleanly
    {
        let (id, ui) = &mut surfaces[2];
        step_headless(gallery, *id, ui, screen)?;
        let light_btn = verification::by_label(ui, "Light")?;
        click_node(gallery, *id, ui, light_btn, screen)?;
        if gallery.app.theme != GalleryTheme::Light {
            return Err("Dual Coexistence topbar theme-light was blocked".into());
        }
        gallery.app.theme = GalleryTheme::Dark;
        step_headless(gallery, *id, ui, screen)?;
        let dialog_trigger = verification::by_label(ui, "Edit project settings")?;
        click_node(gallery, *id, ui, dialog_trigger, screen)?;
        step_headless(gallery, *id, ui, screen)?;
        if ui.tree.layers().paint_order().count() != 1 {
            return Err("Dual Coexistence dialog-trigger did not open modal".into());
        }
        if let Some(dir) = &dump_dir {
            render_png(
                &device,
                &queue,
                &mut renderer,
                ui,
                &gallery.text_cache,
                screen,
                &dir.join("dual-dialog-open.png"),
            )?;
        }
        verify_settings(gallery, ui, screen)?;
    }
    println!(
        "GALLERY_HEADLESS_OK (App, Studio, Dual across Dark/Light/High Contrast/RTL; overlays, staples, and Settings)"
    );
    Ok(())
}

fn verify_studio_asset_selection(
    gallery: &mut HeadlessGallery,
    id: SurfaceId,
    ui: &mut HostedSurface,
    screen: UiSurface,
) -> Result<()> {
    step_headless(gallery, id, ui, screen)?;
    let light_tile = find_nodes_by_key(&ui.tree, ui.root, "tile")
        .into_iter()
        .find(|&tile| {
            ui.tree
                .semantic_node(tile)
                .is_some_and(|node| node.label.as_deref() == Some("Key light"))
        })
        .ok_or("missing Key light tile")?;
    let path = gallery
        .app
        .local_path(id, ui, "studio_selected_asset")
        .ok_or("missing asset selection")?;
    assert_eq!(ui.store.get(path), Some(&4u64.into()));
    click_node(gallery, id, ui, light_tile, screen)?;
    step_headless(gallery, id, ui, screen)?;
    assert_eq!(ui.store.get(path), Some(&5u64.into()));
    Ok(())
}

pub(super) fn run() -> Result<()> {
    let mut headless = false;
    let mut dump_dir = None;
    let mut args = std::env::args().skip(1);
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--headless" => headless = true,
            "--dump-dir" => {
                dump_dir = Some(PathBuf::from(
                    args.next().ok_or("--dump-dir requires a path")?,
                ));
                headless = true;
            }
            _ => {}
        }
    }
    if headless {
        run_headless(dump_dir)
    } else {
        run_native()
    }
}

fn run_native() -> Result<()> {
    let (mut app, mut surfaces) = build_all()?;
    let catalog = StoryCatalog::discover()?;
    let stories = mount_story_catalog(&mut app, &mut surfaces, &catalog)?;
    let [(_, app_ui), (studio_id, studio_ui), (dual_id, dual_ui)] = surfaces;
    let mut host = HostSession::new(
        HostConfig::new(
            "Fret Official Component Gallery (App + Studio + Dual)",
            WINDOW_SIZE[0],
            WINDOW_SIZE[1],
        ),
        app_ui,
    );
    *host.text_cache_mut() = showcase_fonts(false);
    if !host.add_tab(studio_id, studio_ui, KeepLifecycle::Keep)
        || !host.add_tab(dual_id, dual_ui, KeepLifecycle::Keep)
    {
        return Err("could not register gallery views".into());
    }
    for (id, story) in stories {
        if !host.add_tab(id, story, KeepLifecycle::Keep) {
            return Err(format!("could not register story surface {id:?}").into());
        }
    }
    host.run(*app)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use fret_core::{
        KeyChord, KeyCode, KeyStroke, PseudoState, observe::SnapshotMode,
        semantics::SemanticsFlags, text::TextContent,
    };

    const SCREEN: UiSurface = UiSurface::Offscreen {
        width: WINDOW_SIZE[0] as f32,
        height: WINDOW_SIZE[1] as f32,
        scale_factor: 1.0,
    };

    #[test]
    fn registry_directory_override_applies_to_package_loading_and_story_discovery() -> Result<()> {
        const CHILD: &str = "FRET_GALLERY_REGISTRIES_TEST_CHILD";
        if std::env::var_os(CHILD).is_some() {
            let root = PathBuf::from(std::env::var_os("FRET_REGISTRIES_DIR").unwrap());
            let package_error = package::compile(
                "app_showcase.fret",
                &[
                    ("app_showcase.fret", APP_SHOWCASE),
                    ("chrome.fret", GALLERY_CHROME),
                ],
                &[("app", "fret-ui-app")],
            )
            .err()
            .ok_or("package loading ignored the empty registry directory")?;
            let story_error = StoryCatalog::discover()
                .err()
                .ok_or("story discovery ignored the empty registry directory")?;
            assert!(
                package_error
                    .to_string()
                    .contains(root.join("fret-ui-app").to_string_lossy().as_ref()),
                "{package_error}"
            );
            assert!(
                story_error
                    .to_string()
                    .contains(root.join("stories/src").to_string_lossy().as_ref()),
                "{story_error}"
            );
            return Ok(());
        }

        let empty = tempfile::tempdir()?;
        let child = std::process::Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "native::tests::registry_directory_override_applies_to_package_loading_and_story_discovery",
            ])
            .env(CHILD, "1")
            .env("FRET_REGISTRIES_DIR", empty.path())
            .output()?;
        let stdout = String::from_utf8_lossy(&child.stdout);
        assert!(
            child.status.success() && stdout.contains("1 passed; 0 failed"),
            "{stdout}\n{}",
            String::from_utf8_lossy(&child.stderr)
        );
        Ok(())
    }

    #[test]
    fn dual_chrome_switches_the_theme_on_showcases_and_a_catalog_story() -> Result<()> {
        let (mut gallery, [mut app, mut studio, (id, mut dual)]) = HeadlessGallery::new()?;
        let module = gallery.app.mounts[&APP_SURFACE].module();
        let (_, read_only, ty) = module
            .public_bundle_externs()?
            .into_iter()
            .find(|&(name, _, _)| name == RENDER_QUALITY)
            .ok_or("App showcase is missing its render quality extern")?;
        let ty = module
            .bundle_host_type(ty)
            .ok_or("invalid render quality type")?;
        assert!(!read_only);
        assert!(ty.nonnull.is_some());
        assert_eq!(ty.scalar, Some(fret_data::ValueKind::Str));
        let path = app
            .1
            .store
            .find_path(RENDER_QUALITY)
            .ok_or("missing host render quality")?;
        assert_eq!(app.1.store.public_value(path), Some(&text("Balanced")));

        let catalog = StoryCatalog::discover()?;
        let story = catalog
            .iter()
            .find(|story| story.header.id == "studio.workspace")
            .ok_or("missing Studio workspace story")?;
        let story_id = SurfaceId(4);
        let (mut story_ui, mount) = mount_story(story_id, story)?;
        gallery.app.mounts.insert(story_id, mount);
        let mut colors = Vec::new();
        let mut stage_colors = Vec::new();
        let mut collection_inks = Vec::new();
        for (label, expected) in [
            ("Light", GalleryTheme::Light),
            ("High contrast", GalleryTheme::HighContrast),
            ("Dark", GalleryTheme::Dark),
        ] {
            step_headless(&mut gallery, id, &mut dual, SCREEN)?;
            let button = verification::by_label(&dual, label)?;
            let (commands, _) = click_node(&mut gallery, id, &mut dual, button, SCREEN)?;
            assert!(matches!(
                commands.as_slice(),
                [HostCommand::Redraw(APP_SURFACE), HostCommand::Redraw(STUDIO_SURFACE),
                 HostCommand::Redraw(DUAL_SURFACE), HostCommand::Redraw(target)] if *target == story_id
            ));
            assert_eq!(gallery.app.theme, expected);
            let mut color = None;
            for (surface, ui) in [
                (app.0, &mut app.1),
                (studio.0, &mut studio.1),
                (id, &mut dual),
                (story_id, &mut story_ui),
            ] {
                step_headless(&mut gallery, surface, ui, SCREEN)?;
                let bar = verification::required(ui, "showcase_bar")?;
                let background = ui.tree.style(bar).ok_or("missing chrome style")?.background;
                assert_eq!(background.a, 1.0);
                assert_eq!(background, *color.get_or_insert(background));
            }
            let background = color.unwrap();
            assert!(!colors.contains(&background));
            colors.push(background);

            let stage = verification::required(&story_ui, "story_stage")?;
            let stage_color = story_ui
                .tree
                .style(stage)
                .ok_or("missing story stage style")?
                .background;
            assert!(!stage_colors.contains(&stage_color));
            stage_colors.push(stage_color);

            let row_skin = gallery.app.mounts[&app.0]
                .named_node("collection_row_style")
                .ok_or("missing collection row style")?;
            let ink = app
                .1
                .tree
                .style(row_skin)
                .ok_or("missing collection row color")?
                .text_color;
            assert_eq!(ink.a, 1.0);
            assert!(!collection_inks.contains(&ink));
            collection_inks.push(ink);
        }
        let button = verification::by_label(&dual, "Studio")?;
        let (commands, _) = click_node(&mut gallery, id, &mut dual, button, SCREEN)?;
        assert!(matches!(
            commands.as_slice(),
            [
                HostCommand::Show(STUDIO_SURFACE),
                HostCommand::Redraw(STUDIO_SURFACE)
            ]
        ));
        assert!(gallery.app.errors.is_empty(), "{:?}", gallery.app.errors);
        Ok(())
    }

    #[test]
    fn resident_collection_rows_follow_the_active_theme() -> Result<()> {
        let (mut gallery, [(id, mut ui), _, _]) = HeadlessGallery::new()?;
        let mount = &gallery.app.mounts[&id];
        let section = mount
            .live_nodes()
            .find_map(|node| mount.state_path(Some(node), "section"))
            .ok_or("missing App gallery section state")?;
        assert!(ui.store.set(section, 3u64.into()));

        let mut row = None;
        let mut inks = Vec::new();
        for theme in [
            GalleryTheme::Dark,
            GalleryTheme::Light,
            GalleryTheme::HighContrast,
        ] {
            gallery.app.theme = theme;
            step_headless(&mut gallery, id, &mut ui, SCREEN)?;
            let label = verification::text_node(&ui, "Review.png")?;
            assert_eq!(label, *row.get_or_insert(label));
            let ink = ui
                .tree
                .style(label)
                .ok_or("missing pooled row style")?
                .text_color;
            assert_eq!(ink.a, 1.0);
            assert!(!inks.contains(&ink));
            inks.push(ink);
        }
        Ok(())
    }

    #[test]
    fn interleaved_appearance_and_show_requests_redraw_without_errors() -> Result<()> {
        use fret_core::layout::Direction;

        let (mut gallery, [(_, primary), (studio_id, studio), (dual_id, dual)]) =
            HeadlessGallery::new()?;
        let mut config = HostConfig::default();
        config.backend = fret_host::HostBackend::Cpu;
        let mut host = HostSession::new(config, primary);
        assert!(host.add_tab(studio_id, studio, KeepLifecycle::Keep));
        assert!(host.add_tab(dual_id, dual, KeepLifecycle::Keep));

        let interval = Duration::from_millis(4);
        let redraw =
            |host: &mut HostSession, gallery: &mut HeadlessGallery, id, now| -> Result<Color> {
                let ui = host.surface_mut(id).ok_or("Gallery surface missing")?;
                let mut input = headless_frame_input(ui.root, SCREEN);
                input.delta_seconds = interval.as_secs_f32();
                prepare_headless_frame(&mut gallery.app, id, ui, input);
                let frame = ui.step_with_app_at(
                    id,
                    input,
                    now,
                    &mut gallery.text_cache,
                    gallery.app.as_mut(),
                )?;
                assert!(frame.repainted, "{id:?}");
                assert!(!ui.draw_list().commands().is_empty(), "{id:?}");
                assert_eq!(
                    ui.tree.root_direction(),
                    if gallery.app.rtl {
                        Direction::Rtl
                    } else {
                        Direction::Ltr
                    }
                );
                let chrome = verification::required(ui, "showcase_bar")?;
                Ok(ui
                    .tree
                    .style(chrome)
                    .ok_or("Gallery chrome style missing")?
                    .background)
            };

        let mut now = Instant::now();
        let mut active = APP_SURFACE;
        let dark = redraw(&mut host, &mut gallery, active, now)?;
        for (round, (nav, next)) in [
            ("Studio", STUDIO_SURFACE),
            ("Dual", DUAL_SURFACE),
            ("App", APP_SURFACE),
        ]
        .into_iter()
        .cycle()
        .take(24)
        .enumerate()
        {
            let light = round % 4 < 2;
            let theme = if light { "Light" } else { "Dark" };
            let ui = host
                .surface_mut(active)
                .ok_or("Active Gallery surface missing")?;
            let direction =
                verification::by_label(ui, if gallery.app.rtl { "RTL" } else { "LTR" })?;
            let (commands, _) = click_node(&mut gallery, active, ui, direction, SCREEN)?;
            assert!(
                matches!(commands.as_slice(), [HostCommand::Redraw(target)] if *target == active),
                "round {round}: direction commands {commands:?}"
            );

            let appearance = verification::by_label(ui, theme)?;
            let (commands, _) = click_node(&mut gallery, active, ui, appearance, SCREEN)?;
            assert!(
                matches!(
                    commands.as_slice(),
                    [
                        HostCommand::Redraw(APP_SURFACE),
                        HostCommand::Redraw(STUDIO_SURFACE),
                        HostCommand::Redraw(DUAL_SURFACE)
                    ]
                ),
                "round {round}: theme commands {commands:?}"
            );

            let navigation = verification::by_label(ui, nav)?;
            let (commands, _) = click_node(&mut gallery, active, ui, navigation, SCREEN)?;
            assert!(
                matches!(commands.as_slice(), [HostCommand::Show(show), HostCommand::Redraw(target)] if *show == next && *target == next),
                "round {round}: navigation commands {commands:?}"
            );
            assert_eq!(host.prepare_show(gallery.app.as_mut(), next)?, None);
            assert_eq!(gallery.app.rtl, round % 2 == 0);
            assert_eq!(gallery.app.theme == GalleryTheme::Light, light);
            now += interval;
            let background = redraw(&mut host, &mut gallery, next, now)?;
            assert_eq!(background != dark, light, "round {round}");
            active = next;
        }
        assert!(gallery.app.errors.is_empty(), "{:?}", gallery.app.errors);
        Ok(())
    }

    #[test]
    fn gallery_mount_and_paint_fit_on_a_one_mib_stack() -> Result<()> {
        std::thread::Builder::new()
            .stack_size(1024 * 1024)
            .spawn(|| {
                let (mut gallery, mut surfaces) =
                    HeadlessGallery::new().map_err(|error| error.to_string())?;
                for (id, ui) in &mut surfaces {
                    step_headless(&mut gallery, *id, ui, SCREEN)
                        .map_err(|error| error.to_string())?;
                    assert!(!ui.draw_list().commands().is_empty());
                }
                let (id, studio) = &mut surfaces[1];
                verify_studio_asset_selection(&mut gallery, *id, studio, SCREEN)
                    .map_err(|error| error.to_string())?;
                let catalog = StoryCatalog::discover().map_err(|error| error.to_string())?;
                let mut stories = mount_story_catalog(&mut gallery.app, &mut surfaces, &catalog)
                    .map_err(|error| {
                        format!("showcases painted on a 1 MiB stack, catalog mount: {error}")
                    })?;
                for ((id, ui), story) in stories.iter_mut().zip(catalog.iter()) {
                    let [width, height] = story.header.viewport;
                    let screen = UiSurface::Offscreen {
                        width: width as f32,
                        height: height as f32,
                        scale_factor: 1.0,
                    };
                    step_headless(&mut gallery, *id, ui, screen)
                        .map_err(|error| error.to_string())?;
                    assert!(!ui.draw_list().commands().is_empty());
                }
                verify_gallery_tabs(surfaces, stories);
                Ok::<(), String>(())
            })?
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))?;
        Ok(())
    }

    fn verify_gallery_tabs(
        [(_, primary), (studio_id, studio), (dual_id, dual)]: GallerySurfaces,
        stories: Vec<GallerySurface>,
    ) {
        let mut host = HostSession::new(HostConfig::default(), primary);
        assert!(host.add_tab(studio_id, studio, KeepLifecycle::Keep));
        assert!(host.add_tab(dual_id, dual, KeepLifecycle::Keep));
        for (id, ui) in stories {
            assert!(host.add_tab(id, ui, KeepLifecycle::Keep));
        }
    }

    #[test]
    fn headless_font_generics_are_fixed_to_bundled_faces() {
        let mut text = showcase_fonts(true);
        let fonts = text.font_collection_mut();
        let sans = fonts.family_id("Noto Sans").unwrap();
        let mono = fonts.family_id("Fira Mono").unwrap();
        assert!(fonts.family_id("Inter Variable").is_some());
        assert!(fonts.family_id("JetBrains Mono").is_some());
        for generic in [GenericFamily::SystemUi, GenericFamily::SansSerif] {
            assert!(fonts.generic_families(generic).eq([sans]));
        }
        for generic in [GenericFamily::UiMonospace, GenericFamily::Monospace] {
            assert!(fonts.generic_families(generic).eq([mono, sans]));
        }
    }

    #[test]
    fn catalog_surfaces_keep_their_own_store_and_follow_the_showcase_theme() -> Result<()> {
        let (mut gallery, mut showcases) = HeadlessGallery::new()?;
        let catalog = StoryCatalog::discover()?;
        let mut views = mount_story_catalog(&mut gallery.app, &mut showcases, &catalog)?;
        assert_eq!(views.len(), catalog.iter().count());
        assert_eq!(views.len(), 23);
        for ((id, ui), story) in views.iter_mut().zip(catalog.iter()) {
            let palette_open = ui.store.path(PALETTE_OPEN_PATH);
            let mut backgrounds = Vec::new();
            let mut chrome_backgrounds = Vec::new();
            let mut palette_backgrounds = Vec::new();
            let mut coexistence_backgrounds = Vec::new();
            for theme in [
                GalleryTheme::Dark,
                GalleryTheme::Light,
                GalleryTheme::HighContrast,
            ] {
                gallery.app.theme = theme;
                step_headless(&mut gallery, *id, ui, SCREEN)?;
                let stage = verification::required(ui, "story_stage")?;
                backgrounds.push(
                    ui.tree
                        .style(stage)
                        .ok_or("missing story stage")?
                        .background,
                );
                let chrome = verification::required(ui, "showcase_bar")?;
                chrome_backgrounds.push(
                    ui.tree
                        .style(chrome)
                        .ok_or("missing showcase bar")?
                        .background,
                );
                if story.header.id == "coexistence" {
                    let scroll = ui.tree.children(stage)[0];
                    let root_col = ui.tree.children(scroll)[0];
                    coexistence_backgrounds.push(
                        ui.tree
                            .style(root_col)
                            .ok_or("missing coexistence root")?
                            .background,
                    );
                }
                assert!(!ui.draw_list().commands().is_empty());
                if story.header.fixture == Some(StoryFixture::StudioWorkspace) {
                    let outline = verification::required(ui, "outline")?;
                    let control = ui.controls.control(outline).ok_or("missing outliner")?;
                    let outliner = ui.controls.tree_view(control).ok_or("missing tree view")?;
                    assert!(
                        outliner
                            .row_node_by_key(&fret_base::RowKey::Uint(stories::CAMERA))
                            .is_some()
                    );
                }

                // A parked palette defers paint bindings until it becomes visible.
                assert!(ui.store.set(palette_open, UiValue::Bool(true)));
                step_headless(&mut gallery, *id, ui, SCREEN)?;
                let palette = palette_panel(ui).ok_or("missing open command palette panel")?;
                assert!(ui.tree.eligibility(palette).is_painted());
                palette_backgrounds.push(
                    ui.tree
                        .style(palette)
                        .ok_or("missing command palette panel style")?
                        .background,
                );
                assert!(ui.store.set(palette_open, UiValue::Bool(false)));
                step_headless(&mut gallery, *id, ui, SCREEN)?;
                assert!(palette_panel(ui).is_none());
            }
            assert_ne!(backgrounds[0], backgrounds[1]);
            assert_ne!(backgrounds[0], backgrounds[2]);
            assert_ne!(chrome_backgrounds[0], chrome_backgrounds[1]);
            assert_ne!(chrome_backgrounds[0], chrome_backgrounds[2]);
            assert_ne!(
                palette_backgrounds[0], palette_backgrounds[1],
                "{} palette in light theme",
                story.header.id
            );
            assert_ne!(
                palette_backgrounds[0], palette_backgrounds[2],
                "{} palette in high contrast theme",
                story.header.id
            );
            if story.header.id == "coexistence" {
                assert_ne!(coexistence_backgrounds[0], coexistence_backgrounds[1]);
                assert_ne!(coexistence_backgrounds[0], coexistence_backgrounds[2]);
            }
        }

        let workspace = gallery.app.story_surfaces["showcase.story.app.workspace"];
        let (_, ui) = views.iter_mut().find(|(id, _)| *id == workspace).unwrap();
        gallery.app.set_local(workspace, ui, "samples", 24.0.into());
        let local = gallery.app.local_path(workspace, ui, "samples").unwrap();
        assert_eq!(ui.store.get(local), Some(&24.0.into()));
        let (_, app) = &showcases[0];
        let app_samples = gallery.app.local_path(APP_SURFACE, app, "samples").unwrap();
        assert_eq!(app.store.get(app_samples), Some(&8.0.into()));
        Ok(())
    }

    #[test]
    fn settings_drafts_validate_save_undo_discard_and_detect_stale_revisions() -> Result<()> {
        let (mut gallery, [_, _, (id, mut ui)]) = HeadlessGallery::new()?;
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        verify_settings(&mut gallery, &mut ui, SCREEN)
    }

    #[test]
    fn settings_form_uses_the_mounted_dual_component_state() -> Result<()> {
        let (mut gallery, [_, _, (id, mut ui)]) = HeadlessGallery::new()?;
        let mount = &gallery.app.mounts[&id];
        let form = &mut gallery.app.settings;
        let store = &mut ui.store;
        let path = |name| mount.state_path(None, name).expect("missing Dual state");

        form.open(store, mount);
        assert_eq!(store.get(path("settings_open")), Some(&true.into()));
        assert_eq!(store.get(path("draft_name")), Some(&text("Atlas")));
        assert_eq!(store.get(path("draft_samples")), Some(&text("8")));

        assert!(store.set(path("draft_samples"), text("65")));
        assert!(!form.save(store, mount));
        form.refresh(store, mount);
        assert_eq!(store.get(path("settings_dirty")), Some(&true.into()));
        assert_eq!(
            store.get(path("settings_error")),
            Some(&text("Samples must be a whole number from 1 to 64."))
        );
        assert!(settings::change_samples_in_host(store, 24));
        form.refresh(store, mount);
        assert_eq!(store.get(path("settings_stale")), Some(&true.into()));
        assert!(!form.save(store, mount));

        form.open(store, mount);
        form.refresh(store, mount);
        assert_eq!(store.get(path("draft_samples")), Some(&text("24")));
        assert_eq!(store.get(path("settings_stale")), Some(&false.into()));
        assert_eq!(store.get(path("settings_error")), Some(&text("")));
        assert!(store.set(path("draft_name"), text("Atlas Review")));
        assert!(store.set(path("draft_samples"), text("32")));
        assert!(form.save(store, mount));
        assert_eq!(store.get(path("settings_open")), Some(&false.into()));
        let committed = store.find_path(settings::SETTINGS_PATH).unwrap();
        assert_eq!(
            store.get(committed),
            Some(&record([
                ("name", text("Atlas Review")),
                ("samples", 32.into())
            ]))
        );
        assert!(form.undo(store));
        assert_eq!(
            store.get(committed),
            Some(&record([("name", text("Atlas")), ("samples", 24.into())]))
        );
        Ok(())
    }

    #[test]
    fn headless_click_lays_out_a_moved_target_before_picking() -> Result<()> {
        use fret_core::layout::Length;

        let (mut gallery, _) = HeadlessGallery::new()?;
        let id = DUAL_SURFACE;
        let mut store = DataStore::new();
        let x = store.path("test.button_x");
        assert!(store.set(x, Length::Px(10.0).into()));
        let (mut ui, mount) = mount_gallery(
            id,
            fret_data::parse_blueprint(
                r#"
                @fret(1)

                extern readonly button_x: Length = "test.button_x"
                action theme(String) = "showcase.theme"
                export component DualShowcase() {
                    row(w: .fill, h: .fill, pad_top: 10px) {
                        frame(key: "spacer", w: button_x, h: 1px)
                        button(
                            key: "theme_light",
                            w: 48dp,
                            h: 28dp,
                            a11y_label: "Light",
                        ) {
                            on click => emit theme("light")
                        }
                    }
                }
                "#,
            )?,
            &[],
            "DualShowcase",
            store,
            EnvironmentScope::Surface,
        )?;
        ui.controls.attach(&mut ui.tree, &mut ui.store, &mount)?;
        gallery.app.mounts.insert(id, mount);
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        let button = verification::required(&ui, "theme_light")?;
        let old = ui
            .tree
            .visual_bounds(button)
            .ok_or("missing Light button bounds")?;
        assert_eq!(old.x, 10.0);
        assert!(ui.store.set(x, Length::Px(128.0).into()));
        assert_eq!(ui.tree.visual_bounds(button), Some(old));

        click_node(&mut gallery, id, &mut ui, button, SCREEN)?;
        assert_eq!(gallery.app.theme, GalleryTheme::Light);
        assert_eq!(ui.tree.visual_bounds(button).unwrap().x, 128.0);
        Ok(())
    }

    #[test]
    fn app_gallery_disclosure_card_updates_its_bindings() -> Result<()> {
        let (mut gallery, [(id, mut ui), _, _]) = HeadlessGallery::new()?;
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        select_page(&mut gallery, &mut ui, SCREEN, "Craft")?;

        use fret_core::semantics::SemanticsRole;

        for (role, label, path, before, after) in [
            (
                SemanticsRole::Tab,
                "History",
                "workspace_tab",
                1u64.into(),
                2u64.into(),
            ),
            (
                SemanticsRole::Button,
                "Output",
                "expanded",
                1u64.into(),
                2u64.into(),
            ),
            (
                SemanticsRole::Button,
                "Color management",
                "details_open",
                false.into(),
                true.into(),
            ),
            (
                SemanticsRole::Switch,
                "Show transfer activity",
                "transfer_active",
                false.into(),
                true.into(),
            ),
        ] {
            let node = verification::by_role_label(&ui, role, label)?;
            let path = gallery.app.local_path(id, &ui, path).unwrap();
            assert_eq!(ui.store.get(path), Some(&before), "{label}");
            let _ = ui.tree.scroll_into_view(ui.root, node);
            click_node(&mut gallery, id, &mut ui, node, SCREEN)?;
            step_headless(&mut gallery, id, &mut ui, SCREEN)?;
            assert_eq!(ui.store.get(path), Some(&after), "{label}");
        }
        verification::by_role_label(
            &ui,
            fret_core::semantics::SemanticsRole::Status,
            "Preparing preview",
        )?;
        verification::scroll_page(&mut gallery, &mut ui, SCREEN)?;
        Ok(())
    }

    #[test]
    fn app_staples_and_pooled_collections_use_the_gallery_paths() -> Result<()> {
        use fret_core::semantics::{SemanticsRole, SortDirection};

        let (mut gallery, [(id, mut ui), _, _]) = HeadlessGallery::new()?;
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        select_page(&mut gallery, &mut ui, SCREEN, "Collections")?;
        let table = verification::required(&ui, "data_table")?;
        let headers = verification::required(&ui, "data_table_columns")?;
        let viewport = verification::required(&ui, "data_table_viewport")?;
        assert_eq!(
            ui.tree.semantic_node(table).map(|node| node.role),
            Some(SemanticsRole::Table)
        );
        assert_eq!(ui.tree.parent(headers), Some(table));
        assert_eq!(ui.tree.parent(viewport), Some(table));
        assert_eq!(
            ui.tree.semantic_node(headers).map(|node| node.role),
            Some(SemanticsRole::Row)
        );
        assert_ne!(
            ui.tree.semantic_node(viewport).map(|node| node.role),
            Some(SemanticsRole::Table)
        );
        assert_eq!(ui.tree.children(headers).len(), 2);
        let mut rows = 0;
        let mut pending = ui.tree.children(viewport).to_vec();
        while let Some(node) = pending.pop() {
            if ui
                .tree
                .semantic_node(node)
                .is_some_and(|node| node.role == SemanticsRole::Row)
            {
                rows += 1;
            } else {
                pending.extend_from_slice(ui.tree.children(node));
            }
        }
        assert_eq!(rows, collections::EXPORTS.len());

        let name = verification::by_role_label(&ui, SemanticsRole::ColumnHeader, "Export")?;
        let _ = ui.tree.scroll_into_view(ui.root, name);
        click_node(&mut gallery, id, &mut ui, name, SCREEN)?;
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        let sort_direction =
            |ui: &HostedSurface| ui.tree.semantic_node(name)?.properties?.sort_direction;
        assert_eq!(sort_direction(&ui), Some(SortDirection::Ascending));
        assert_eq!(ui.tree.focused(), Some(name));
        dispatch_gallery_event(&mut gallery, id, &mut ui, gallery_key(KeyCode::Enter));
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        assert_eq!(sort_direction(&ui), Some(SortDirection::Descending));

        let clip = ui.tree.parent(name).ok_or("missing name header clip")?;
        let divider = find_node_by_key(&ui.tree, clip, "data_table_resize")
            .ok_or("missing name resize divider")?;
        let width = ui
            .tree
            .bounds(name)
            .ok_or("missing name header bounds")?
            .width;
        let bounds = ui
            .tree
            .visual_bounds(divider)
            .ok_or("missing divider bounds")?;
        let start = [
            bounds.x + bounds.width * 0.5,
            bounds.y + bounds.height * 0.5,
        ];
        let end = [start[0] + 24.0, start[1]];
        for (phase, point) in [
            (PointerPhase::Down(PointerButton::Primary), start),
            (PointerPhase::Move([24.0, 0.0]), end),
            (PointerPhase::Up(PointerButton::Primary), end),
        ] {
            assert!(
                dispatch_gallery_event(
                    &mut gallery,
                    id,
                    &mut ui,
                    phase.at(PointerId::Mouse, point)
                )
                .0
                .consumed
            );
        }
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        let resized = ui
            .tree
            .bounds(name)
            .ok_or("missing resized header bounds")?
            .width;
        assert!(
            (resized - width - 24.0).abs() < 0.01,
            "{width} -> {resized}"
        );
        assert_eq!(sort_direction(&ui), Some(SortDirection::Descending));

        let next = verification::by_label(&ui, "Next")?;
        let _ = ui.tree.scroll_into_view(ui.root, next);
        click_node(&mut gallery, id, &mut ui, next, SCREEN)?;
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        assert!(
            ui.tree
                .snapshot(SnapshotMode::Public)
                .nodes
                .iter()
                .any(|node| {
                    ui.tree.text_content(node.id).map(TextContent::as_str) == Some("Cover.png")
                })
        );
        let name = verification::by_role_label(&ui, SemanticsRole::ColumnHeader, "Export")?;
        let paginated = ui
            .tree
            .bounds(name)
            .ok_or("missing paginated header bounds")?
            .width;
        assert!(
            (paginated - resized).abs() < 0.01,
            "name width changed on Next: {resized} -> {paginated}"
        );
        let grid = verification::required(&ui, "data_grid_viewport")?;
        let tile = verification::required(&ui, "hero-preview")?;
        assert_eq!(ui.tree.parent(tile), Some(grid));
        assert_eq!(
            ui.tree.semantic_node(tile).map(|node| node.role),
            Some(SemanticsRole::Option)
        );
        let _ = ui.tree.scroll_into_view(ui.root, tile);
        click_node(&mut gallery, id, &mut ui, tile, SCREEN)?;
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        assert!(ui.tree.pseudo_state(tile).contains(PseudoState::SELECTED));

        let cover = verification::text_node(&ui, "Cover.png")?;
        let dark = ui.tree.style(cover).unwrap().text_color;
        let light = verification::by_label(&ui, "Light")?;
        click_node(&mut gallery, id, &mut ui, light, SCREEN)?;
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        assert_eq!(gallery.app.theme, GalleryTheme::Light);
        assert_eq!(verification::text_node(&ui, "Cover.png")?, cover);
        let light = ui.tree.style(cover).unwrap().text_color;
        assert_eq!([dark.a, light.a], [1.0, 1.0]);
        assert_ne!(dark, light);
        select_page(&mut gallery, &mut ui, SCREEN, "Workspace")?;
        verify_staples(&mut gallery, &mut ui, SCREEN)
    }

    #[test]
    fn gallery_toast_deck_promotes_the_next_notification() -> Result<()> {
        let (mut gallery, [(id, mut ui), _, _]) = HeadlessGallery::new()?;
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        let viewport = gallery.app.toast_viewport.unwrap();
        for message in [
            "First notification",
            "Second notification",
            "Third notification",
        ] {
            gallery.app.push_toast(id, &mut ui, message, None);
        }
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        let base = &ui.controls;
        assert_eq!(
            base.toast_presentations(viewport)
                .filter(|entry| entry.node.is_some())
                .count(),
            3
        );
        let front = base
            .toast_presentations(viewport)
            .next()
            .unwrap()
            .node
            .unwrap();
        let dismiss = verification::descendant_with_label(&ui, front, "Dismiss notification")?;
        let bounds = ui
            .tree
            .visual_bounds(dismiss)
            .ok_or("missing dismiss bounds")?;
        let hit = ui.tree.hit_test(
            ui.root,
            [
                bounds.x + bounds.width * 0.5,
                bounds.y + bounds.height * 0.5,
            ],
        );
        click_node(&mut gallery, id, &mut ui, dismiss, SCREEN)?;
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        let base = &ui.controls;
        assert_eq!(
            base.toast_presentations(viewport).count(),
            2,
            "toast dismiss {dismiss:?} at {bounds:?}, hit {hit:?}"
        );
        assert_eq!(
            base.toast_presentations(viewport)
                .next()
                .unwrap()
                .toast
                .message
                .as_str(),
            "Second notification"
        );
        Ok(())
    }

    #[test]
    fn studio_and_dual_outliners_mount_rows_and_commit_host_selection() -> Result<()> {
        let (mut gallery, [_, studio, dual]) = HeadlessGallery::new()?;
        for (id, mut ui) in [studio, dual] {
            step_headless(&mut gallery, id, &mut ui, SCREEN)?;
            let outline = verification::required(&ui, "outline")?;
            let view = ui
                .controls
                .tree_view(ui.controls.control(outline).unwrap())
                .unwrap();
            let row = view
                .row_node_by_key(&fret_base::RowKey::Uint(stories::KEY_LIGHT))
                .unwrap_or_else(|| panic!("missing Key light row on {id:?}"));
            click_node(&mut gallery, id, &mut ui, row, SCREEN)?;
            step_headless(&mut gallery, id, &mut ui, SCREEN)?;
            let path = ui.store.find_path("gallery.outliner_selection").unwrap();
            assert_eq!(
                ui.store.get(path).and_then(UiValue::as_list),
                Some([stories::KEY_LIGHT.into()].as_slice())
            );
            assert!(ui.tree.pseudo_state(row).contains(PseudoState::SELECTED));
        }
        Ok(())
    }

    #[test]
    fn gallery_menu_uses_native_check_submenu_and_tooltip_dwell() -> Result<()> {
        use fret_core::behaviors::LayerKind;

        let (mut gallery, [(id, mut ui), _, _]) = HeadlessGallery::new()?;
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        select_page(&mut gallery, &mut ui, SCREEN, "Craft")?;
        let tip = verification::by_role_label(&ui, SemanticsRole::Box, "Preview help")?;
        assert_eq!(verification::part(&ui, tip, "trigger")?, tip);
        let _ = ui.tree.scroll_into_view(ui.root, tip);
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        let bounds = ui
            .tree
            .visual_bounds(tip)
            .ok_or("missing tooltip trigger bounds")?;
        dispatch_gallery_event(
            &mut gallery,
            id,
            &mut ui,
            InputEvent::PointerMove {
                id: fret_core::PointerId::Mouse,
                point: [bounds.x + 8.0, bounds.y + 8.0],
                delta: [0.0; 2],
            },
        );
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        assert!(
            !ui.tree
                .surface_layers(ui.root)
                .any(|layer| layer.kind == LayerKind::Tooltip)
        );
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        assert!(
            ui.tree
                .surface_layers(ui.root)
                .any(|layer| layer.kind == LayerKind::Tooltip)
        );

        let trigger = verification::by_label(&ui, "Actions")?;
        let _ = ui.tree.scroll_into_view(ui.root, trigger);
        click_node(&mut gallery, id, &mut ui, trigger, SCREEN)?;
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        let separator = ui
            .tree
            .snapshot(SnapshotMode::Public)
            .nodes
            .into_iter()
            .find(|node| {
                node.semantics.role == SemanticsRole::Separator
                    && ui.tree.eligibility(node.id).is_painted()
            })
            .ok_or("missing menu separator")?
            .id;
        assert_eq!(
            ui.tree.semantic_node(separator).map(|node| node.role),
            Some(fret_core::semantics::SemanticsRole::Separator)
        );
        let check =
            verification::by_role_label(&ui, SemanticsRole::MenuItemCheckBox, "Include grid")?;
        click_node(&mut gallery, id, &mut ui, check, SCREEN)?;
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        assert!(
            ui.tree
                .semantic_flags(check)
                .contains(SemanticsFlags::CHECKED)
        );
        assert_eq!(
            ui.store.get(ui.store.find_path(MENU_SELECTION).unwrap()),
            Some(&3u64.into())
        );
        if ui
            .tree
            .surface_layers(ui.root)
            .all(|layer| layer.kind != LayerKind::Menu)
        {
            click_node(&mut gallery, id, &mut ui, trigger, SCREEN)?;
            step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        }
        let submenu = verification::by_role_label(&ui, SemanticsRole::MenuItem, "Export")?;
        click_node(&mut gallery, id, &mut ui, submenu, SCREEN)?;
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        let child = ui
            .tree
            .surface_layers(ui.root)
            .rfind(|layer| layer.kind == LayerKind::Menu)
            .ok_or("missing submenu panel")?
            .root;
        assert_ne!(child, verification::part(&ui, trigger, "content")?);
        assert_eq!(ui.tree.layer_surface(child), Some(ui.root));
        let choice = verification::descendant_with_label(&ui, child, "PNG")?;
        click_node(&mut gallery, id, &mut ui, choice, SCREEN)?;
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        assert_eq!(
            ui.store.get(ui.store.find_path(MENU_SELECTION).unwrap()),
            Some(&5u64.into())
        );
        Ok(())
    }

    #[test]
    fn packaged_password_input_keeps_plaintext_out_of_actions_inspector_accesskit_and_clipboard()
    -> Result<()> {
        use accesskit::{Action, ActionRequest, Role, TreeId};
        use fret_a11y::{Accessibility, GraftTarget};

        const SENTINEL: &str = "ExampleDraftOnly9";
        let source = r#"@fret(1)
            import { PasswordInput } from "@fret_ui/app"
            action submit() = "audit.submit"
            export component PasswordAudit() {
                state password: Secret<String> = ""
                PasswordInput(value <=> password, label: "Preview password", error: "Password is required", show_submit: true) {
                    on submit => emit submit()
                }
            }
        "#;
        let blueprint = package::compile(
            "password.fret",
            &[("password.fret", source)],
            &[("app", "fret-ui-app")],
        )?;
        let (mut ui, mut mount) = mount_gallery(
            APP_SURFACE,
            blueprint,
            &custom_tags(),
            "PasswordAudit",
            DataStore::new(),
            EnvironmentScope::Surface,
        )?;
        ui.controls.attach(&mut ui.tree, &mut ui.store, &mount)?;
        let frame = SurfaceFrameInput::new(
            ui.root,
            fret_core::layout::ViewportMetrics::new([320.0, 160.0]),
            1.0,
            0.0,
        );
        let mut text_cache = showcase_fonts(true);
        ui.step(frame, &mut text_cache, [&mut mount])?;
        let input = mount
            .live_nodes()
            .find(|&node| mount.part(node) == Some("input") && ui.tree.text_edit(node).is_some())
            .ok_or("missing password input part")?;
        let submit = mount
            .live_nodes()
            .find(|&node| {
                ui.tree
                    .authored_semantics(node)
                    .and_then(|semantics| semantics.label.as_deref())
                    == Some("Submit")
            })
            .ok_or("missing password submit trigger")?;
        assert!(ui.tree.set_focus_in(ui.root, input));
        let response = ui.controls.dispatch(
            &mut ui.tree,
            &mut ui.store,
            ui.root,
            InputEvent::TextCommit(SENTINEL.into()),
            Default::default(),
        );
        assert!(response.consumed);
        assert!(ui.tree.set_text_selection_utf16(input, [0, SENTINEL.len()]));
        assert_eq!(ui.tree.copy_selection(ui.root), None);
        assert_eq!(ui.tree.cut_selection(ui.root, ChangeSource::Keyboard), None);
        assert!(ui.tree.pending_actions().is_empty());
        assert!(ui.store.drain_actions(&mut ui.tree).is_empty());

        let mut bridge = Accessibility::default();
        bridge.set_active(true);
        let updates = bridge.update(
            &ui.tree,
            ui.root,
            &mut text_cache,
            GraftTarget {
                tree_id: TreeId::ROOT,
                scale: 1.0,
            },
        );
        let published = |id| {
            updates
                .iter()
                .flat_map(|update| &update.nodes)
                .find(|(published, _)| *published == id)
                .map(|(_, node)| node)
        };
        let editor_id = bridge
            .published_id(input)
            .ok_or("missing AccessKit password input")?;
        let editor = published(editor_id).unwrap();
        assert_eq!(editor.role(), Role::PasswordInput);
        assert!(
            editor.children().is_empty()
                && editor.value().is_none()
                && editor.text_selection().is_none()
        );
        let [label] = editor.labelled_by() else {
            return Err("expected one password label".into());
        };
        let [error_text, error_alert] = editor.described_by() else {
            return Err("expected password error text and its alert container".into());
        };
        assert_eq!(editor.error_message(), Some(*error_alert));
        let label = published(*label).ok_or("missing public password label")?;
        let error = published(*error_text).ok_or("missing public password error")?;
        let alert = published(*error_alert).ok_or("missing password error alert")?;
        assert_eq!(alert.role(), Role::Alert);
        assert!(alert.children().contains(error_text));
        assert_eq!(label.label().or(label.value()), Some("Preview password"));
        assert_eq!(
            error.label().or(error.value()),
            Some("Password is required")
        );
        assert!(!format!("{updates:?}").contains(SENTINEL));
        let inspector = ui.tree.snapshot(SnapshotMode::Inspector);
        assert!(inspector.nodes.iter().any(|node| node.id == input));
        assert!(!format!("{inspector:?}").contains(SENTINEL));
        assert!(
            !format!(
                "{:?}",
                ui.store.inspect_paths(usize::MAX).collect::<Vec<_>>()
            )
            .contains(SENTINEL)
        );

        let assert_submit = |ui: &mut HostedSurface, expected_source| -> Result<()> {
            let actions = ui.store.drain_actions(&mut ui.tree);
            assert!(!serde_json::to_string(&actions)?.contains(SENTINEL));
            assert!(
                matches!(actions.as_slice(), [UiAction::Trigger { action, source, payload: None, .. }]
                if *source == expected_source && ui.store.action_interner().resolve(*action) == Some("audit.submit"))
            );
            Ok(())
        };
        let response = ui.controls.dispatch(
            &mut ui.tree,
            &mut ui.store,
            ui.root,
            gallery_key(KeyCode::Enter),
            Default::default(),
        );
        assert!(response.consumed);
        assert_submit(&mut ui, input)?;
        assert!(
            ui.accessibility_action(
                APP_SURFACE,
                &mut (),
                &bridge,
                ActionRequest {
                    action: Action::Click,
                    target_tree: TreeId::ROOT,
                    target_node: bridge
                        .published_id(submit)
                        .ok_or("missing AccessKit submit")?,
                    data: None,
                },
            )
        );
        assert_submit(&mut ui, submit)?;
        assert!(
            ui.tree
                .text_edit(input)
                .is_some_and(|draft| draft.draft() == SENTINEL)
        );
        Ok(())
    }

    #[test]
    fn native_palette_updates_shortcuts_and_executes_with_the_original_row_focus() -> Result<()> {
        let (mut gallery, [_, (id, mut ui), _]) = HeadlessGallery::new()?;
        let screen = SCREEN;
        step_headless(&mut gallery, id, &mut ui, screen)?;
        let root = ui.root;
        let mut modifiers = ui.tree.shortcut_platform().primary_modifiers();
        modifiers.shift = true;
        let event = InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Character("p".into()), modifiers),
            repeat: false,
        };
        let open_palette =
            |gallery: &mut HeadlessGallery, ui: &mut HostedSurface, focus| -> Result<()> {
                assert!(ui.tree.set_focus_in(root, focus));
                assert!(!gallery.app.intercept_input(id, ui, &event));
                let mut response = ui.controls.dispatch(
                    &mut ui.tree,
                    &mut ui.store,
                    root,
                    event.clone(),
                    Default::default(),
                );
                assert!(response.consumed);
                let _ = gallery.settle_input(id, ui, Some(&event), &mut response);
                step_headless(gallery, id, ui, screen)
            };

        let clear = verification::by_label(&ui, "Clear")?;
        open_palette(&mut gallery, &mut ui, clear)?;
        let disabled = verification::by_role_label(&ui, SemanticsRole::Option, "Rename")?;
        assert!(
            ui.tree
                .semantic_flags(disabled)
                .contains(SemanticsFlags::DISABLED)
        );
        let panel = palette_panel(&ui).ok_or("missing open command palette")?;
        let close = verification::descendant_with_label(&ui, panel, "Close")?;
        click_node(&mut gallery, id, &mut ui, close, screen)?;
        step_headless(&mut gallery, id, &mut ui, screen)?;
        assert!(palette_panel(&ui).is_none(), "Close left the palette open");
        assert_eq!(ui.tree.focused(), Some(clear));

        let outline = verification::required(&ui, "outline")?;
        let view = ui
            .controls
            .tree_view(ui.controls.control(outline).unwrap())
            .unwrap();
        let row = view
            .row_node_by_key(&fret_base::RowKey::Uint(stories::CAMERA))
            .ok_or("missing Camera Rig row")?;
        click_node(&mut gallery, id, &mut ui, row, screen)?;
        open_palette(&mut gallery, &mut ui, outline)?;
        let context = &gallery.app.palette_contexts[&id];
        assert_eq!(context.surface(), root);
        assert_eq!(context.seat(), fret_core::SeatId::PRIMARY);
        assert_eq!(context.focus(), Some(outline));
        assert_eq!(context.entity(), Some(&stories::CAMERA.into()));
        let search = find_node_by_key(&ui.tree, root, "command_palette_search")
            .ok_or("missing palette search")?;
        assert_eq!(ui.tree.focused(), Some(search));
        let panel = verification::required(&ui, "command_palette_panel")?;
        assert!(matches!(
            ui.tree.layer_placement(panel).map(|layer| layer.target),
            Some(fret_core::behaviors::PlacementTarget::ViewportTop(_))
        ));
        dispatch_gallery_event(
            &mut gallery,
            id,
            &mut ui,
            InputEvent::TextCommit("export".into()),
        );
        step_headless(&mut gallery, id, &mut ui, screen)?;
        assert!(verification::by_role_label(&ui, SemanticsRole::Option, "Rename").is_err());
        assert!(ui.tree.set_text_selection_utf16(search, [0, 6]));
        dispatch_gallery_event(
            &mut gallery,
            id,
            &mut ui,
            InputEvent::TextCommit(" REN ".into()),
        );
        step_headless(&mut gallery, id, &mut ui, screen)?;
        let result = verification::by_role_label(&ui, SemanticsRole::Option, "Rename")?;
        let shortcut = ui
            .tree
            .find_by_key(result, "showcase_palette_shortcut")
            .or_else(|| {
                let mount = &gallery.app.mounts[&id];
                ui.tree
                    .children(result)
                    .iter()
                    .copied()
                    .find(|&node| mount.part(node) == Some("shortcut"))
            })
            .ok_or("missing shortcut label")?;
        assert_eq!(
            ui.tree.text_content(shortcut).map(TextContent::as_str),
            Some("F2")
        );

        let rename = ui.store.action_interner_mut().intern(RENAME_ROW);
        assert!(ui.tree.commands_mut().remap(
            rename,
            Some(KeyChord::single(KeyStroke::logical(
                KeyCode::Function(4),
                Default::default()
            )))
        ));
        step_headless(&mut gallery, id, &mut ui, screen)?;
        assert_eq!(
            ui.tree.text_content(shortcut).map(TextContent::as_str),
            Some("F4")
        );
        let result = verification::by_role_label(&ui, SemanticsRole::Option, "Rename")?;
        let previous = gallery.app.status.clone();
        click_node(&mut gallery, id, &mut ui, result, screen)?;
        assert_eq!(gallery.app.status, previous);
        assert!(ui.store.has_pending_publication(&ui.tree));
        step_headless(&mut gallery, id, &mut ui, screen)?;
        assert_eq!(
            gallery.app.status,
            format!("Rename requested for scene object {}", stories::CAMERA)
        );
        assert_eq!(ui.tree.focused(), Some(outline));
        assert_eq!(ui.tree.surface_layers(root).count(), 0);
        Ok(())
    }

    #[test]
    fn quality_select_outside_click_on_samples_increase_dismisses_first_then_steps() -> Result<()> {
        let (mut gallery, [(id, mut ui), _, _]) = HeadlessGallery::new()?;
        let screen = SCREEN;
        step_headless(&mut gallery, id, &mut ui, screen)?;
        select_page(&mut gallery, &mut ui, screen, "Workspace")?;

        let samples_path = gallery
            .app
            .local_path(id, &ui, "samples")
            .ok_or("missing gallery samples binding")?;
        assert_eq!(ui.store.get(samples_path), Some(&UiValue::F64(8.0)));

        let trigger = verification::by_role_label(&ui, SemanticsRole::ComboBox, "Quality")?;
        click_node(&mut gallery, id, &mut ui, trigger, screen)?;
        step_headless(&mut gallery, id, &mut ui, screen)?;
        assert_eq!(
            ui.tree
                .surface_layers(ui.root)
                .filter(|layer| layer.kind == fret_core::behaviors::LayerKind::Popover)
                .count(),
            1,
            "Quality select dropdown must be open before clicking Samples +"
        );

        let increase = verification::by_label(&ui, "Increase value")?;
        // 1st click outside an open Select closes the dropdown and swallows activation.
        click_node(&mut gallery, id, &mut ui, increase, screen)?;
        step_headless(&mut gallery, id, &mut ui, screen)?;
        assert_eq!(
            ui.tree
                .surface_layers(ui.root)
                .filter(|layer| layer.kind == fret_core::behaviors::LayerKind::Popover)
                .count(),
            0,
            "first outside click on Samples + must close the Quality dropdown"
        );
        assert_eq!(
            ui.store.get(samples_path),
            Some(&UiValue::F64(8.0)),
            "first outside click must be swallowed by the open Select dropdown"
        );

        // 2nd click now steps Samples cleanly.
        click_node(&mut gallery, id, &mut ui, increase, screen)?;
        step_headless(&mut gallery, id, &mut ui, screen)?;
        assert_eq!(
            ui.store.get(samples_path),
            Some(&UiValue::F64(9.0)),
            "second click on Samples + must increment Samples once the dropdown is closed"
        );
        Ok(())
    }
}
