use std::{
    collections::{BTreeMap, btree_map::Entry},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

use fret_base::{BaseRuntime, CONTROL_TAGS, Toast, ToastTimer, TreeViewSkin, UiSurfaceRuntime};
use fret_core::{
    ActionId, ChangeSource, CommandAvailability, CommandContext, CommandDescriptor, EditPhase,
    InputEvent, InputResponse, NodeId, PointerButton, PointerId, UiAction, UiTree, UiValue,
    behaviors::KeepLifecycle,
    input::PointerPhase,
    text::{Blob, GenericFamily, TextLayoutCache},
};
use fret_data::{
    BlueprintError, ColorScheme, DataStore, SurfaceEnvironment, UiBlueprint,
    asset::{
        AssetBytes, AssetProvider, AssetStatus, AssetUri, CompositeAssetProvider, LoadOutcome,
        MemoryAssetProvider, load_blueprint,
    },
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
use fret_ui_assets::BuiltinAssetProvider;
use winit::window::Theme;

mod collections;
mod settings;
#[allow(dead_code)]
#[path = "../../../../kits/fret-tooling/src/stories.rs"]
mod stories;
mod verification;

use collections::GalleryCollections;
use settings::SettingsForm;
use stories::{STORY_ENTRY, StoryCatalog, StoryFixture, StoryMotion};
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

const GALLERY_CHROME: &str = include_str!("chrome.fret");

const STORY_CHROME: &str = r#"
import "gallery_chrome.fret"
import "@fret-ui/app/components/toast.fret" as app
import "@fret-ui/stories/app/_command_palette.fret" as commands
style (.story-shell) {
    width: 100vw
    height: 100vh
    flex-direction: "column"
}
style (.story-stage) {
    width: 100%
    height: 0px
    min-height: 0px
    flex-grow: 1
    flex-direction: "column"
    bg: $(surface.base)
}
style (.story-scroll) {
    width: 100%
    height: 0px
    min-height: 0px
    flex-grow: 1
    flex-direction: "column"
}
"#;

const APP_SHELL_FRET: &str = r#"
@fret(1)

import "gallery_chrome.fret"
import "@fret-ui/app/gallery.fret" as app
extern render_quality: String? = "gallery.render_quality"
theme dark @theme(palette: "dark") {
    import "@fret-ui/app/themes/dark.fret" as app
}
theme light @theme(palette: "light") {
    import "@fret-ui/app/themes/light.fret" as app
}
theme high_contrast @theme(contrast: true) {
    import "@fret-ui/app/themes/high_contrast.fret" as app
}
style (.showcase-root) {
    width: 100vw
    height: 100vh
    flex-direction: "column"
    clip-children: true
    bg: $(app::surface.base)
}
template Showcase {
    box &showcase_root {
        key: "showcase_root"
        class: "showcase-root"
        direction: $(locale.dir)
        ShowcaseBar &showcase_chrome(view: "app")
        app::Gallery &gallery(hosted_collections: true, selected_render_quality <=> render_quality)
    }
}
"#;

const STUDIO_SHELL_FRET: &str = r#"
@fret(1)

import "gallery_chrome.fret"
import "@fret-ui/studio/gallery.fret"
import "@fret-ui/stories/app/_command_palette.fret" as commands
theme dark @theme(palette: "dark") {
    import "@fret-ui/studio/themes/dark.fret"
    import "@fret-ui/app/themes/dark.fret" as app
    import "@fret-ui/app/themes/dark.fret" as commands
}
theme light @theme(palette: "light") {
    import "@fret-ui/studio/themes/light.fret"
    import "@fret-ui/app/themes/light.fret" as app
    import "@fret-ui/app/themes/light.fret" as commands
}
theme high_contrast @theme(contrast: true) {
    import "@fret-ui/studio/themes/high_contrast.fret"
    import "@fret-ui/app/themes/high_contrast.fret" as app
    import "@fret-ui/app/themes/high_contrast.fret" as commands
}
style (.showcase-root) {
    width: 100vw
    height: 100vh
    flex-direction: "column"
    clip-children: true
    bg: $(surface.base)
}
style (.showcase-stage) {
    width: 100%
    height: 0px
    flex-grow: 1
    padding: 8px
}
template Showcase {
    box &showcase_root {
        key: "showcase_root"
        class: "showcase-root"
        direction: $(locale.dir)
        ShowcaseBar &showcase_chrome(view: "studio")
        box &showcase_stage {
            class: "showcase-stage"
            Gallery &gallery()
        }
        commands::GalleryCommandPalette &palette()
    }
}
"#;

const DUAL_SHELL_FRET: &str = r#"
@fret(1)

import "gallery_chrome.fret"
import "@fret-ui/app/index.fret" as app
import "@fret-ui/stories/app/_command_palette.fret" as commands
import "@fret-ui/studio/gallery.fret" as studio
theme dark @theme(palette: "dark") {
    import "@fret-ui/app/themes/dark.fret" as app
    import "@fret-ui/app/themes/dark.fret" as commands
    import "@fret-ui/studio/themes/dark.fret" as studio
}
theme light @theme(palette: "light") {
    import "@fret-ui/app/themes/light.fret" as app
    import "@fret-ui/app/themes/light.fret" as commands
    import "@fret-ui/studio/themes/light.fret" as studio
}
theme high_contrast @theme(contrast: true) {
    import "@fret-ui/app/themes/high_contrast.fret" as app
    import "@fret-ui/app/themes/high_contrast.fret" as commands
    import "@fret-ui/studio/themes/high_contrast.fret" as studio
}
action preview_settings_open() = "preview.settings.open"
action preview_settings_reload() = "preview.settings.reload"
action preview_settings_close() = "preview.settings.close"
action preview_settings_save() = "preview.settings.save"
action preview_settings_undo() = "preview.settings.undo"
struct ShowcaseSettings {
    name: String
    samples: Int
}
extern readonly committed_settings: ShowcaseSettings = "showcase.settings"
extern readonly settings_can_undo: Bool? = "showcase.settings_can_undo"
state settings_open: Bool = false
state settings_dirty: Bool = false
state settings_stale: Bool = false
state settings_error: String = ""
state draft_name: String = ""
state draft_samples: String = ""
state live_sync: Bool = true
style (.showcase-root) {
    width: 100vw
    height: 100vh
    flex-direction: "column"
    clip-children: true
    bg: $(studio::surface.base)
}
style (.showcase-dual-stage) {
    width: 100%
    height: 0px
    min-height: 0px
    flex-grow: 1
    padding: 12px
    gap: 12px
    align-items: "stretch"
}
style (.showcase-dual-app-pane) {
    width: clamp(230px, 28vw, 336px)
    flex-shrink: 0
    flex-direction: "column"
    gap: $(app::space.md)
    padding: $(app::space.md)
    bg: $(app::surface.base)
    border-width: 1
    border-color: $(app::border.subtle)
    radius: $(app::radius.lg)
}
style (.showcase-settings-body) {
    flex-direction: "column"
    gap: $(app::space.md)
}
style (.showcase-settings-summary) {
    color: $(app::text.primary)
    font-family: $(app::font.ui)
    font-size: $(app::font.size-md)
    font-variant-numeric: "tabular"
}
style (.showcase-settings-warning) {
    color: $(app::status.warning)
    font-family: $(app::font.ui)
    font-size: $(app::font.size-md)
}
style (.showcase-dual-studio-pane) {
    width: 0px
    min-width: 0px
    height: 100%
    flex-grow: 1
    border-width: 1
    border-color: $(studio::border.subtle)
    radius: $(studio::radius.sm)
    padding: 6px
    bg: $(studio::surface.base)
}
template Showcase {
    box &showcase_root {
        key: "showcase_root"
        class: "showcase-root"
        direction: $(locale.dir)
        ShowcaseBar &showcase_chrome(view: "dual")
        box &dual_stage {
            class: "showcase-dual-stage"
            box &dual_app_pane {
                class: "showcase-dual-app-pane"
                app::CardFrame &dual_app_card(title: "Project settings", description: "App workspace settings alongside the Studio inspector.") {
                    slot default {
                        app::Badge &dual_badge(label: "Ready", tone: Success)
                        text &committed_name {
                            key: "committed_name"
                            class: "showcase-settings-summary"
                            value: f"Project: {(committed_settings).name}"
                        }
                        text &committed_samples {
                            key: "committed_samples"
                            class: "showcase-settings-summary"
                            value: f"Samples: {(committed_settings).samples}"
                        }
                        app::Switch &dual_sync(label: "Live preview sync", checked <=> live_sync)
                        app::Dialog &settings(
                            open: settings_open,
                            title: "Project settings",
                            trigger_label: "Edit project settings",
                            confirm_label: "Save",
                            request_open: true,
                            request_dismiss: true,
                            show_cancel: true,
                            show_confirm: true,
                        ) {
                            on open => emit preview_settings_open()
                            on close => emit preview_settings_close()
                            on dismiss => emit preview_settings_close()
                            on confirm => emit preview_settings_save()
                            slot body {
                                box &settings_fields {
                                    class: "showcase-settings-body"
                                    if (settings_stale) {
                                        text &settings_conflict {
                                            key: "settings_conflict"
                                            role: "alert"
                                            aria-live: "assertive"
                                            class: "showcase-settings-warning"
                                            value: "Project settings changed elsewhere. Reload to edit the current values."
                                        }
                                        app::Button &settings_reload(label: "Reload settings", variant: Outline, test_id: "settings-reload") {
                                            on activate => emit preview_settings_reload()
                                        }
                                    }
                                    app::Input &settings_name(label: "Project name", value <=> draft_name, autofocus: true)
                                    app::Input &settings_samples(label: "Samples", description: settings_error == "" ? "Range: 1–64 samples." : "", error: settings_error, value <=> draft_samples, numeric: true)
                                    if (settings_dirty) {
                                        text &settings_dirty {
                                            key: "settings_dirty"
                                            role: "status"
                                            class: "showcase-settings-summary"
                                            value: "Unsaved changes"
                                        }
                                    }
                                }
                            }
                        }
                        app::Button &settings_undo(part: "trigger", label: "Undo settings change", variant: Ghost, disabled: !(settings_can_undo ?? false), test_id: "settings-undo") {
                            on activate => emit preview_settings_undo()
                        }
                    }
                }
            }
            box &dual_studio_wrap {
                class: "showcase-dual-studio-pane"
                studio::Gallery &studio_content()
            }
        }
        commands::GalleryCommandPalette &palette()
    }
}
"#;

fn blueprint(assets: &mut impl AssetProvider, uri: &str) -> Result<UiBlueprint> {
    match load_blueprint(assets, &AssetUri::new(uri)?)? {
        LoadOutcome::Ready(blueprint) => Ok(blueprint),
        LoadOutcome::Pending { uris, .. } => Err(format!("pending assets: {uris:?}").into()),
    }
}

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
    for fixture in [
        StoryFixture::AppWorkspace,
        StoryFixture::AppCraft,
        StoryFixture::AppCollections,
        StoryFixture::StudioWorkspace,
    ] {
        fixture.seed(&mut store);
    }
    set_list(
        &mut store,
        "gallery.sections",
        [
            ("workspace", "Workspace & Settings"),
            ("craft", "Craft & Overlays"),
            ("data", "Data & Collections"),
        ]
        .map(|(id, label)| record([("id", text(id)), ("label", text(label))])),
    );
    store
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
) -> Result<(Box<HostedSurface>, MountedBlueprint)> {
    mount_gallery(
        id,
        blueprint,
        tags,
        "Showcase",
        seed_gallery_store(),
        EnvironmentScope::Surface,
    )
}

fn mount_gallery(
    id: SurfaceId,
    blueprint: UiBlueprint,
    tags: &[CustomTagSpec],
    entry: &str,
    mut store: DataStore,
    environment: EnvironmentScope,
) -> Result<(Box<HostedSurface>, MountedBlueprint)> {
    let mut tree = UiTree::new();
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
                        && args.and_then(UiValue::as_str).is_some()
                }),
        );
    }
    let compiled = blueprint.compile(tags)?;
    let mount = compiled.mount(
        &mut tree,
        &mut store,
        entry,
        MountOptions {
            track_changes: true,
            environment,
            ..Default::default()
        },
    )?;
    let ui = Box::new(HostedSurface::new(
        tree,
        store,
        BaseRuntime::default(),
        mount.root(),
    ));
    Ok((ui, mount))
}

fn showcase_fonts(headless: bool) -> TextLayoutCache {
    let mut text = TextLayoutCache::new();
    #[cfg(all(feature = "system-fonts", not(target_arch = "wasm32")))]
    if !headless {
        text = TextLayoutCache::with_system_fonts();
    }
    text.register_font_blob(Blob::new(Arc::new(ttf_noto_sans::REGULAR)));
    let mut assets = BuiltinAssetProvider::new();
    for uri in [
        "@fret-ui/app/fonts/InterVariable.ttf",
        "@fret-ui/app/fonts/JetBrainsMonoVariable.ttf",
    ] {
        let AssetStatus::Ready {
            bytes: AssetBytes::Static(bytes),
            ..
        } = assets.fetch(uri)
        else {
            unreachable!("packaged gallery font {uri}");
        };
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
    story_fixtures: BTreeMap<SurfaceId, StoryFixture>,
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
                        ("id", UiValue::I64(i64::from(command.action.0))),
                        ("label", text(&command.label)),
                        ("shortcut", text(shortcut.as_deref().unwrap_or(""))),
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
        ["workspace_page", "craft_page", "studio_gallery"]
            .into_iter()
            .filter_map(|key| ui.tree.find_by_key(ui.root, key))
            .find_map(|scope| mount.module_local_path(&ui.store, scope, name))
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
        if self.story_surfaces.values().any(|&surface| surface == id) {
            let themes: &[_] = match self.theme {
                GalleryTheme::Dark => &["showcase_dark"],
                GalleryTheme::Light => &["showcase_light"],
                GalleryTheme::HighContrast => &["showcase_dark", "showcase_high_contrast"],
            };
            mount.set_themes(
                runtime.frame.tree,
                runtime.frame.store,
                themes.iter().map(|&name| name.into()),
            )?;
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
                .and_then(|row| view.row_key(row))
                .map(|key| text(key));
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
                && matches!(
                    ui.store.resolve_path(*path),
                    Some("gallery.outliner_selection" | "gallery.render_quality")
                )
            {
                if let Some(value) = ui
                    .store
                    .get(*path)
                    .and_then(|baseline| mode.apply_to(baseline))
                {
                    let _ = ui.store.set(*path, value.clone());
                    if let Some(key) = ui.controls.edit_key_for_action(&action)
                        && let Some(revision) = ui.store.revision(*path)
                    {
                        ui.controls.acknowledge_write(
                            &mut ui.tree,
                            &mut ui.store,
                            key,
                            fret_base::WriteOutcome::Accepted {
                                canonical: value,
                                revision,
                            },
                        );
                    }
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
            if let Some(mount) = self.mounts.get(&id) {
                for (fixture, key) in [
                    (StoryFixture::AppWorkspace, "workspace_page"),
                    (StoryFixture::AppCraft, "craft_page"),
                ] {
                    if (id == APP_SURFACE || self.story_fixtures.get(&id) == Some(&fixture))
                        && let Some(scope) = ui.tree.find_by_key(ui.root, key)
                    {
                        fixture.apply_action_at(
                            &mut ui.store,
                            action_id,
                            payload.as_ref(),
                            |store, name| mount.module_local_path(store, scope, name),
                        );
                    }
                }
            }
            let Some(name) = ui.store.action_interner().resolve(action_id) else {
                continue;
            };
            let arg = payload.as_ref().and_then(UiValue::as_str).unwrap_or("");
            if let Some(motion) = self.motion.get_mut(&id) {
                motion.apply_action(name, arg);
            }
            match name {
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
                    commands.push(HostCommand::Redraw(id));
                }
                "showcase.dir" => {
                    self.rtl = !self.rtl;
                    self.status = format!("Direction -> {}", if self.rtl { "RTL" } else { "LTR" });
                    commands.push(HostCommand::Redraw(id));
                }
                "gallery.export" => {
                    self.status = "Opened Export Dialog".into();
                }
                "gallery.export.cancel" => {
                    self.status = "Export Dialog cancelled".into();
                }
                "gallery.export.confirm" => {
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
                "gallery.confirm.open" | "gallery.confirm.cancel" => {}
                "gallery.confirm.apply" => {
                    self.status = "Review notes cleared".into();
                }
                "gallery.menu.select" => {
                    self.status = format!("Menu action: {arg}");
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
                        .and_then(UiValue::as_i64)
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
                    self.status = format!("Rename requested for scene object {arg}");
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
                        match name {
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
                    set_str(&mut ui.store, "gallery.active_tool", arg);
                    self.status = format!("Active tool -> {arg}");
                }
                "fret-ui-studio.assets.select" => {
                    self.set_local(id, ui, "studio_selected_asset", text(arg));
                    self.status = format!("Selected asset: {arg}");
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
                    } else if let Some(rows) = StoryFixture::StudioWorkspace.log_rows() {
                        set_list(&mut ui.store, "gallery.log", rows);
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

fn build_all() -> Result<(GalleryApp, GallerySurfaces)> {
    let mut shells = MemoryAssetProvider::default();
    for (uri, source) in [
        ("gallery_chrome.fret", GALLERY_CHROME),
        ("app_showcase.fret", APP_SHELL_FRET),
        ("studio_showcase.fret", STUDIO_SHELL_FRET),
        ("dual_showcase.fret", DUAL_SHELL_FRET),
    ] {
        shells.insert(uri, AssetBytes::Static(source.as_bytes()))?;
    }
    let mut assets = CompositeAssetProvider::new(shells, BuiltinAssetProvider::new())?;
    let tags = custom_tags();
    let (mut app_ui, mut app_mount) = mount_showcase(
        APP_SURFACE,
        blueprint(&mut assets, "app_showcase.fret")?,
        &tags,
    )?;
    let (mut studio_ui, mut studio_mount) = mount_showcase(
        STUDIO_SURFACE,
        blueprint(&mut assets, "studio_showcase.fret")?,
        &tags,
    )?;
    let (mut dual_ui, mut dual_mount) = mount_showcase(
        DUAL_SURFACE,
        blueprint(&mut assets, "dual_showcase.fret")?,
        &tags,
    )?;

    for (ui, mount) in [
        (&mut app_ui, &mut app_mount),
        (&mut studio_ui, &mut studio_mount),
        (&mut dual_ui, &mut dual_mount),
    ] {
        ui.controls.attach(&mut ui.tree, &mut ui.store, mount)?;
    }
    for (ui, mount, template) in [
        (&mut studio_ui, &studio_mount, "TreeOutlinerRow"),
        (&mut dual_ui, &dual_mount, "studio::TreeOutlinerRow"),
    ] {
        mount_outliner(ui, mount, template, StoryFixture::StudioWorkspace)?;
    }
    let toast_viewport = app_mount
        .live_nodes()
        .find(|&node| app_mount.tag(node) == Some("toast_viewport"))
        .and_then(|node| app_ui.controls.control(node))
        .ok_or("App gallery is missing its toast viewport")?;
    let mut mounts = BTreeMap::new();
    mounts.insert(APP_SURFACE, app_mount);
    mounts.insert(STUDIO_SURFACE, studio_mount);
    mounts.insert(DUAL_SURFACE, dual_mount);
    let app = GalleryApp {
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
        story_fixtures: BTreeMap::new(),
        #[cfg(test)]
        errors: Vec::new(),
    };
    Ok((
        app,
        [
            (APP_SURFACE, app_ui),
            (STUDIO_SURFACE, studio_ui),
            (DUAL_SURFACE, dual_ui),
        ],
    ))
}

fn mount_outliner(
    ui: &mut HostedSurface,
    mount: &MountedBlueprint,
    template: &str,
    fixture: StoryFixture,
) -> Result<()> {
    if let Some(rows) = fixture.outliner_rows() {
        let outline = verification::required(ui, "outline")?;
        let control = ui
            .controls
            .control(outline)
            .ok_or("Scene Objects outliner control missing")?;
        ui.controls.set_tree_view_skin(
            &mut ui.tree,
            &mut ui.store,
            mount,
            control,
            TreeViewSkin::new(mount.module().clone(), template, 16),
        )?;
        ui.controls
            .set_tree_view_rows(&mut ui.tree, &mut ui.store, control, rows)?;
    }
    Ok(())
}

fn mount_story(
    id: SurfaceId,
    story: &stories::Story<'_>,
) -> Result<(Box<HostedSurface>, MountedBlueprint)> {
    let content = if story.header.fixture == Some(StoryFixture::StudioWorkspace) {
        format!("{STORY_ENTRY}()")
    } else {
        format!(r#"scroll_view &story_scroll {{ class: "story-scroll"; {STORY_ENTRY}() }}"#)
    };
    let theme_pkg = if story.uri.as_str().contains("/studio/") {
        "@fret-ui/studio"
    } else {
        "@fret-ui/app"
    };
    let shell = format!(
        r#"@fret(1)
import {:?}
{STORY_CHROME}
theme showcase_dark {{
    import "@fret-ui/app/themes/dark.fret" as app
    import "@fret-ui/app/themes/dark.fret" as commands
    import "@fret-ui/studio/themes/dark.fret" as studio
    import "{theme_pkg}/themes/dark.fret"
}}
theme showcase_light {{
    import "@fret-ui/app/themes/light.fret" as app
    import "@fret-ui/app/themes/light.fret" as commands
    import "@fret-ui/studio/themes/light.fret" as studio
    import "{theme_pkg}/themes/light.fret"
}}
theme showcase_high_contrast {{
    import "@fret-ui/app/themes/high_contrast.fret" as app
    import "@fret-ui/app/themes/high_contrast.fret" as commands
    import "@fret-ui/studio/themes/high_contrast.fret" as studio
    import "{theme_pkg}/themes/high_contrast.fret"
}}
template Showcase {{
    box &story_shell {{
        class: "story-shell"
        direction: $(locale.dir)
        ShowcaseBar &showcase_chrome(view: "story")
        box &story_stage {{ key: "story_stage"; class: "story-stage"; {content} }}
        commands::GalleryCommandPalette &palette()
        app::ToastViewport &story_toasts()
    }}
}}
"#,
        story.uri.as_str(),
    );
    let mut shells = MemoryAssetProvider::default();
    shells.insert(
        "gallery_chrome.fret",
        AssetBytes::Static(GALLERY_CHROME.as_bytes()),
    )?;
    shells.insert(
        "story_showcase.fret",
        AssetBytes::Shared(shell.into_bytes().into()),
    )?;
    let mut assets = CompositeAssetProvider::new(shells, BuiltinAssetProvider::new())?;
    let document = blueprint(&mut assets, "story_showcase.fret")?;
    debug_assert!(document.source_snapshots.iter().any(|snapshot| {
        snapshot.uri() == Some(&story.uri) && snapshot.bytes() == story.source.as_bytes()
    }));
    let mut store = DataStore::new();
    seed_showcase_chrome(&mut store);
    if let Some(fixture) = story.header.fixture {
        fixture.seed(&mut store);
    }
    let viewport = fret_core::layout::ViewportMetrics::new(story.header.viewport.map(|n| n as f32));
    let mut environment = SurfaceEnvironment::new(viewport, 1.0, 1.0);
    environment.color_scheme = Some(ColorScheme::Dark);
    let (mut ui, mount) = mount_gallery(
        id,
        document,
        &custom_tags(),
        "Showcase",
        store,
        EnvironmentScope::Initial(environment),
    )?;
    ui.controls.attach(&mut ui.tree, &mut ui.store, &mount)?;
    if let Some(fixture) = story.header.fixture {
        mount_outliner(&mut ui, &mount, "TreeOutlinerRow", fixture)?;
    }
    Ok((ui, mount))
}

fn mount_story_catalog(
    app: &mut GalleryApp,
    showcases: &mut GallerySurfaces,
    catalog: &StoryCatalog<'_>,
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
        if let Some(fixture) = story.header.fixture {
            app.story_fixtures.insert(id, fixture);
            if fixture == StoryFixture::AppCraft {
                app.motion.insert(id, StoryMotion::default());
            }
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
    app: GalleryApp,
    text_cache: TextLayoutCache,
    frame_times: BTreeMap<SurfaceId, Instant>,
}

impl HeadlessGallery {
    fn new() -> Result<(Self, GallerySurfaces)> {
        let (app, surfaces) = build_all()?;
        let text_cache = showcase_fonts(true);
        let gallery = Self {
            app,
            text_cache,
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
            &mut self.app,
            &mut ClipboardService::default(),
            (HostWindowId::PRIMARY, id),
            event,
            response,
            &mut self.text_cache,
        )
    }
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
        &mut gallery.app,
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
        &mut gallery.app,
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
        ui.step_with_app_at(id, input, now, &mut gallery.text_cache, &mut gallery.app)?;
    }
    Ok(())
}

fn run_headless(dump_dir: Option<PathBuf>) -> Result<()> {
    let (mut gallery, mut surfaces) = HeadlessGallery::new()?;
    let provider = BuiltinAssetProvider::new();
    let catalog = StoryCatalog::discover(provider.story_sources())?;
    let stories = mount_story_catalog(&mut gallery.app, &mut surfaces, &catalog)?;
    verify_headless(&mut gallery, &mut surfaces, stories, &catalog, dump_dir)
}

fn verify_headless(
    gallery: &mut HeadlessGallery,
    surfaces: &mut GallerySurfaces,
    stories: Vec<GallerySurface>,
    catalog: &StoryCatalog<'_>,
    dump_dir: Option<PathBuf>,
) -> Result<()> {
    let instance = wgpu::Instance::default();
    let adapter = pollster::block_on(instance.request_adapter(&Default::default()))?;
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default()))?;
    let mut renderer = fret_wgpu::WgpuUiRenderer::new(&device, &adapter)?;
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
                    &gallery.text_cache,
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
                    &gallery.text_cache,
                )?;
                if stats.draw_calls == 0 {
                    return Err(format!("surface {id:?} rendered zero draw calls").into());
                }
            }
        }
    }
    // Verify HiDPI 2x rendering on App Dark (matches macOS Retina displays).
    gallery.app.theme = GalleryTheme::Dark;
    gallery.app.rtl = false;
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
        let trigger = find_node_by_key(&ui.tree, ui.root, "dialog_trigger")
            .ok_or("missing dialog-trigger")?;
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
        let cancel =
            find_node_by_key(&ui.tree, ui.root, "dialog_cancel").ok_or("missing dialog-cancel")?;
        click_node(gallery, *id, ui, cancel, screen)?;
        step_headless(gallery, *id, ui, screen)?;
        if ui.tree.layers().paint_order().count() != 0 {
            return Err("App dialog-cancel did not close modal layer".into());
        }
        select_page(gallery, ui, screen, "Craft & Overlays")?;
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
        let trigger =
            find_node_by_key(&ui.tree, ui.root, "menu_trigger").ok_or("missing menu-trigger")?;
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
        select_page(gallery, ui, screen, "Workspace & Settings")?;
        // 4. Open Select dropdown
        let trigger = find_node_by_key(&ui.tree, ui.root, "select_trigger")
            .ok_or("missing select-trigger")?;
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
        select_page(gallery, ui, screen, "Craft & Overlays")?;
        // 5. Toggle Accordion second section ("Metadata")
        let toggles = find_nodes_by_key(&ui.tree, ui.root, "accordion_toggle");
        if toggles.len() < 2 {
            return Err("expected at least 2 accordion toggles".into());
        }
        click_node(gallery, *id, ui, toggles[1], screen)?;
        step_headless(gallery, *id, ui, screen)?;
        if gallery.app.get_local_str(*id, ui, "accordion_expanded") != Some("metadata") {
            return Err("App accordion click did not expand 'metadata'".into());
        }
        if let Some(dir) = &dump_dir
            && let Some(scroll) = find_node_by_key(&ui.tree, ui.root, "showcase_scroll")
        {
            for (name, theme) in [
                ("app-dark-scrolled.png", GalleryTheme::Dark),
                ("app-light-scrolled.png", GalleryTheme::Light),
            ] {
                gallery.app.theme = theme;
                let _ = ui.tree.set_scroll_offset(scroll, [0.0, 620.0]);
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
            let _ = ui.tree.set_scroll_offset(scroll, [0.0, 0.0]);
            gallery.app.theme = GalleryTheme::Dark;
            step_headless(gallery, *id, ui, screen)?;
        }
        select_page(gallery, ui, screen, "Data & Collections")?;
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
        select_page(gallery, ui, screen, "Workspace & Settings")?;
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
        let light_btn = verification::by_test_id(ui, "theme-light")?;
        click_node(gallery, *id, ui, light_btn, screen)?;
        if gallery.app.theme != GalleryTheme::Light {
            return Err("Dual Coexistence topbar theme-light was blocked".into());
        }
        gallery.app.theme = GalleryTheme::Dark;
        step_headless(gallery, *id, ui, screen)?;
        let dialog_trigger = find_node_by_key(&ui.tree, ui.root, "dialog_trigger")
            .ok_or("missing dual dialog-trigger")?;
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
    let tiles = find_nodes_by_key(&ui.tree, ui.root, "tile");
    let light_tile = *tiles
        .get(1)
        .ok_or("expected at least 2 Studio asset tiles")?;
    click_node(gallery, id, ui, light_tile, screen)?;
    step_headless(gallery, id, ui, screen)?;
    if gallery.app.get_local_str(id, ui, "studio_selected_asset") != Some("light") {
        return Err("Studio AssetTile click did not select 'light'".into());
    }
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
    let provider = BuiltinAssetProvider::new();
    let catalog = StoryCatalog::discover(provider.story_sources())?;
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
    host.run(app)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use fret_core::{
        KeyChord, KeyCode, KeyStroke, NodeKind, PseudoState, observe::SnapshotMode,
        semantics::SemanticsFlags,
    };

    const SCREEN: UiSurface = UiSurface::Offscreen {
        width: WINDOW_SIZE[0] as f32,
        height: WINDOW_SIZE[1] as f32,
        scale_factor: 1.0,
    };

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
                let frame =
                    ui.step_with_app_at(id, input, now, &mut gallery.text_cache, &mut gallery.app)?;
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
            ("nav-studio", STUDIO_SURFACE),
            ("nav-dual", DUAL_SURFACE),
            ("nav-app", APP_SURFACE),
        ]
        .into_iter()
        .cycle()
        .take(24)
        .enumerate()
        {
            let light = round % 4 < 2;
            let theme = if light { "theme-light" } else { "theme-dark" };
            let ui = host
                .surface_mut(active)
                .ok_or("Active Gallery surface missing")?;
            let mut commands = Vec::new();
            for test_id in ["dir-toggle", theme, nav] {
                let button = verification::by_test_id(ui, test_id)?;
                commands.extend(click_node(&mut gallery, active, ui, button, SCREEN)?.0);
            }
            let [
                HostCommand::Redraw(direction),
                HostCommand::Redraw(appearance),
                HostCommand::Show(show),
                HostCommand::Redraw(target),
            ] = commands.as_slice()
            else {
                panic!("round {round}: unexpected commands {commands:?}");
            };
            assert_eq!(
                (*direction, *appearance, *show, *target),
                (active, active, next, next)
            );
            assert_eq!(host.prepare_show(&mut gallery.app, *show)?, None);
            assert_eq!(gallery.app.rtl, round % 2 == 0);
            assert_eq!(gallery.app.theme == GalleryTheme::Light, light);
            now += interval;
            let background = redraw(&mut host, &mut gallery, *target, now)?;
            assert_eq!(background != dark, light, "round {round}");
            active = *show;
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
                let provider = BuiltinAssetProvider::new();
                let catalog = StoryCatalog::discover(provider.story_sources())
                    .map_err(|error| error.to_string())?;
                let mut stories = mount_story_catalog(&mut gallery.app, &mut surfaces, &catalog)
                    .map_err(|error| error.to_string())?;
                for (id, ui) in &mut surfaces {
                    step_headless(&mut gallery, *id, ui, SCREEN)
                        .map_err(|error| error.to_string())?;
                    assert!(!ui.draw_list().commands().is_empty());
                }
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
                let (id, studio) = &mut surfaces[1];
                verify_studio_asset_selection(&mut gallery, *id, studio, SCREEN)
                    .map_err(|error| error.to_string())?;
                let [(_, primary), (studio_id, studio), (dual_id, dual)] = surfaces;
                let mut host = HostSession::new(HostConfig::default(), primary);
                assert!(host.add_tab(studio_id, studio, KeepLifecycle::Keep));
                assert!(host.add_tab(dual_id, dual, KeepLifecycle::Keep));
                for (id, ui) in stories {
                    assert!(host.add_tab(id, ui, KeepLifecycle::Keep));
                }
                Ok::<(), String>(())
            })?
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic))?;
        Ok(())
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
        let provider = BuiltinAssetProvider::new();
        let catalog = StoryCatalog::discover(provider.story_sources())?;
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
                    assert!(outliner.row_node("camera").is_some());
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
    fn headless_click_lays_out_a_moved_target_before_picking() -> Result<()> {
        let (mut gallery, _) = HeadlessGallery::new()?;
        let id = DUAL_SURFACE;
        let (mut ui, mount) = mount_showcase(
            id,
            fret_data::parse_blueprint(
                r#"
                @fret(1)

                extern readonly button_x: Int? = "test.button_x"
                action theme(String) = "showcase.theme"
                template Showcase {
                    box &stage {
                        button &theme_light {
                            key: "theme_light"
                            position: "absolute"
                            inset-left: button_x ?? 0
                            inset-top: 10px
                            width: 48px
                            height: 28px
                            label: "Light"
                            on click => emit theme("light")
                        }
                    }
                }
                "#,
            )?,
            &[],
        )?;
        ui.controls.attach(&mut ui.tree, &mut ui.store, &mount)?;
        gallery.app.mounts.insert(id, mount);
        let x = ui.store.path("test.button_x");
        assert!(ui.store.set(x, 10_i64.into()));
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        let button = verification::required(&ui, "theme_light")?;
        let old = ui
            .tree
            .visual_bounds(button)
            .ok_or("missing Light button bounds")?;
        assert_eq!(old.x, 10.0);
        assert!(ui.store.set(x, 128_i64.into()));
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
        select_page(&mut gallery, &mut ui, SCREEN, "Craft & Overlays")?;

        for (key, index, path, before, after) in [
            ("tab", 1, "workspace_tab", text("overview"), text("history")),
            (
                "accordion_toggle",
                1,
                "accordion_expanded",
                text("preview"),
                text("metadata"),
            ),
            (
                "collapsible_toggle",
                0,
                "details_open",
                false.into(),
                true.into(),
            ),
            ("switch", 0, "transfer_active", false.into(), true.into()),
        ] {
            let card = verification::required(&ui, "craft_page")?;
            let node = find_nodes_by_key(&ui.tree, card, key)[index];
            let path = gallery.app.local_path(id, &ui, path).unwrap();
            assert_eq!(ui.store.get(path), Some(&before), "{key}");
            let _ = ui.tree.scroll_into_view(ui.root, node);
            click_node(&mut gallery, id, &mut ui, node, SCREEN)?;
            step_headless(&mut gallery, id, &mut ui, SCREEN)?;
            assert_eq!(ui.store.get(path), Some(&after), "{key}");
        }
        verification::by_role_label(
            &ui,
            fret_core::semantics::SemanticsRole::Status,
            "Preparing preview",
        )?;
        Ok(())
    }

    #[test]
    fn app_staples_and_pooled_collections_use_the_gallery_paths() -> Result<()> {
        use fret_core::semantics::{SemanticsRole, SortDirection};

        let (mut gallery, [(id, mut ui), _, _]) = HeadlessGallery::new()?;
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        select_page(&mut gallery, &mut ui, SCREEN, "Data & Collections")?;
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

        let name = find_node_by_key(&ui.tree, headers, "name").ok_or("missing name header")?;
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
        assert!(ui.tree.snapshot(SnapshotMode::Public).nodes.iter().any(|node| {
            matches!(ui.tree.kind(node.id), Some(NodeKind::Text(label)) if label == "Cover.png")
        }));
        let name = find_node_by_key(&ui.tree, headers, "name").ok_or("missing name header")?;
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
        select_page(&mut gallery, &mut ui, SCREEN, "Workspace & Settings")?;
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
        let dismiss = find_node_by_key(&ui.tree, front, "toast_dismiss")
            .ok_or("missing front card dismiss button")?;
        click_node(&mut gallery, id, &mut ui, dismiss, SCREEN)?;
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        let base = &ui.controls;
        assert_eq!(base.toast_presentations(viewport).count(), 2);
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
                .row_node("key")
                .unwrap_or_else(|| panic!("missing Key light row on {id:?}"));
            click_node(&mut gallery, id, &mut ui, row, SCREEN)?;
            step_headless(&mut gallery, id, &mut ui, SCREEN)?;
            let path = ui.store.find_path("gallery.outliner_selection").unwrap();
            assert_eq!(
                ui.store.get(path).and_then(UiValue::as_list),
                Some([text("key")].as_slice())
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
        select_page(&mut gallery, &mut ui, SCREEN, "Craft & Overlays")?;
        let tip = verification::by_label(&ui, "Preview help")?;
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

        let trigger = verification::required(&ui, "menu_trigger")?;
        let _ = ui.tree.scroll_into_view(ui.root, trigger);
        click_node(&mut gallery, id, &mut ui, trigger, SCREEN)?;
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        let separator = verification::required(&ui, "menu_separator")?;
        assert_eq!(
            ui.tree.semantic_node(separator).map(|node| node.role),
            Some(fret_core::semantics::SemanticsRole::Separator)
        );
        let check = verification::required(&ui, "menu_check")?;
        click_node(&mut gallery, id, &mut ui, check, SCREEN)?;
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        assert!(
            ui.tree
                .semantic_flags(check)
                .contains(SemanticsFlags::CHECKED)
        );
        assert_eq!(
            gallery.app.get_local_str(id, &ui, "menu_selection"),
            Some("grid")
        );
        if ui
            .tree
            .surface_layers(ui.root)
            .all(|layer| layer.kind != LayerKind::Menu)
        {
            click_node(&mut gallery, id, &mut ui, trigger, SCREEN)?;
            step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        }
        let submenu = verification::required(&ui, "menu_submenu")?;
        click_node(&mut gallery, id, &mut ui, submenu, SCREEN)?;
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        let child = verification::required(&ui, "menu_submenu_panel")?;
        assert_eq!(ui.tree.layer_surface(child), Some(ui.root));
        let choice =
            find_node_by_key(&ui.tree, child, "menu_option").ok_or("missing submenu option")?;
        click_node(&mut gallery, id, &mut ui, choice, SCREEN)?;
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        assert_eq!(
            gallery.app.get_local_str(id, &ui, "menu_selection"),
            Some("png")
        );
        Ok(())
    }

    #[test]
    fn packaged_password_input_keeps_plaintext_out_of_actions_inspector_accesskit_and_clipboard()
    -> Result<()> {
        use accesskit::{Role, TreeId};
        use fret_a11y::{Accessibility, GraftTarget};

        const SENTINEL: &str = "ExampleDraftOnly9";
        let mut shell = MemoryAssetProvider::default();
        shell.insert(
            "password.fret",
            AssetBytes::Static(
                br#"
            @fret(1)
            import "@fret-ui/app/index.fret"
            import "@fret-ui/app/themes/light.fret"
            action submit() = "audit.submit"
            template Showcase {
                PasswordInput(label: "Preview password", error: "Password is required", show_submit: true) {
                    on submit => emit submit()
                }
            }
        "#,
            ),
        )?;
        let mut provider = CompositeAssetProvider::new(shell, BuiltinAssetProvider::new())?;
        let (mut ui, mut mount) = mount_showcase(
            APP_SURFACE,
            blueprint(&mut provider, "password.fret")?,
            &custom_tags(),
        )?;
        let frame = SurfaceFrameInput::new(
            ui.root,
            fret_core::layout::ViewportMetrics::new([320.0, 160.0]),
            1.0,
            0.0,
        );
        let mut text_cache = showcase_fonts(true);
        ui.step(frame, &mut text_cache, [&mut mount])?;
        let find_part = |part| {
            mount
                .live_nodes()
                .find(|&node| mount.part(node) == Some(part))
        };
        let input = mount
            .live_nodes()
            .find(|&node| mount.part(node) == Some("input") && ui.tree.text_edit(node).is_some())
            .ok_or("missing password input part")?;
        let submit = find_part("submit").ok_or("missing password submit part")?;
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
        let [error] = editor.described_by() else {
            return Err("expected one password error description".into());
        };
        let label = published(*label).ok_or("missing public password label")?;
        let error = published(*error).ok_or("missing public password error")?;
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
        assert!(ui.tree.activate_semantic(ui.root, submit));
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

        let clear =
            find_node_by_key(&ui.tree, root, "clear").ok_or("missing Clear Diagnostics button")?;
        open_palette(&mut gallery, &mut ui, clear)?;
        let disabled = find_node_by_key(&ui.tree, root, "showcase_palette_result")
            .ok_or("missing disabled Rename result")?;
        assert!(
            ui.tree
                .semantic_flags(disabled)
                .contains(SemanticsFlags::DISABLED)
        );
        let close = find_node_by_key(&ui.tree, root, "command_palette_close")
            .ok_or("missing palette close button")?;
        click_node(&mut gallery, id, &mut ui, close, screen)?;
        step_headless(&mut gallery, id, &mut ui, screen)?;

        let outline = verification::required(&ui, "outline")?;
        let view = ui
            .controls
            .tree_view(ui.controls.control(outline).unwrap())
            .unwrap();
        let row = view.row_node("camera").ok_or("missing Camera Rig row")?;
        click_node(&mut gallery, id, &mut ui, row, screen)?;
        open_palette(&mut gallery, &mut ui, outline)?;
        let context = &gallery.app.palette_contexts[&id];
        assert_eq!(context.surface(), root);
        assert_eq!(context.seat(), fret_core::SeatId::PRIMARY);
        assert_eq!(context.focus(), Some(outline));
        assert_eq!(context.entity(), Some(&text("camera")));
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
        assert!(find_node_by_key(&ui.tree, root, "showcase_palette_result").is_none());
        assert!(ui.tree.set_text_selection_utf16(search, [0, 6]));
        dispatch_gallery_event(
            &mut gallery,
            id,
            &mut ui,
            InputEvent::TextCommit(" REN ".into()),
        );
        step_headless(&mut gallery, id, &mut ui, screen)?;
        let shortcut = find_node_by_key(&ui.tree, root, "showcase_palette_shortcut")
            .ok_or("missing shortcut label")?;
        assert!(
            matches!(ui.tree.kind(shortcut), Some(NodeKind::Text(label)) if label.as_str() == "F2")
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
        assert!(
            matches!(ui.tree.kind(shortcut), Some(NodeKind::Text(label)) if label.as_str() == "F4")
        );
        let result = find_node_by_key(&ui.tree, root, "showcase_palette_result")
            .ok_or("missing Rename result")?;
        let previous = gallery.app.status.clone();
        click_node(&mut gallery, id, &mut ui, result, screen)?;
        assert_eq!(gallery.app.status, previous);
        assert!(ui.store.has_pending_publication(&ui.tree));
        step_headless(&mut gallery, id, &mut ui, screen)?;
        assert_eq!(
            gallery.app.status,
            "Rename requested for scene object camera"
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
        select_page(&mut gallery, &mut ui, screen, "Workspace & Settings")?;

        let samples_path = gallery
            .app
            .local_path(id, &ui, "samples")
            .ok_or("missing gallery samples binding")?;
        assert_eq!(ui.store.get(samples_path), Some(&UiValue::F64(8.0)));

        let trigger = find_node_by_key(&ui.tree, ui.root, "select_trigger")
            .ok_or("missing Quality select")?;
        click_node(&mut gallery, id, &mut ui, trigger, screen)?;
        step_headless(&mut gallery, id, &mut ui, screen)?;
        assert_eq!(
            ui.tree.layers().paint_order().count(),
            1,
            "Quality select dropdown must be open before clicking Samples +"
        );

        let increase = find_node_by_key(&ui.tree, ui.root, "number_increase")
            .ok_or("missing Samples + button")?;
        // 1st click outside an open Select closes the dropdown and swallows activation.
        click_node(&mut gallery, id, &mut ui, increase, screen)?;
        step_headless(&mut gallery, id, &mut ui, screen)?;
        assert_eq!(
            ui.tree.layers().paint_order().count(),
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
