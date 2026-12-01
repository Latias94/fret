//! Interactive showcase of Fret's official App (18) and Studio (10) `.fret` component registries,
//! plus Dual-Registry same-window coexistence with live Dark/Light/High-Contrast and LTR/RTL switching.
//!
//! Run from the repository root:
//! `cargo run --release -p fret-host --example gallery`
//! Pass `--headless` to verify all three views offscreen without opening a window.

use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use fret_core::{
    InputEvent, InputResponse, UiAction, UiTree, UiValue,
    behaviors::KeepLifecycle,
    text::{Blob, GenericFamily},
};
use fret_data::{
    DataStore, UiBlueprint,
    asset::{AssetBytes, AssetProvider, AssetStatus, AssetUri, LoadOutcome, load_blueprint},
    patch::{CustomPropSpec, CustomTagSpec, MountOptions, MountedBlueprint},
    value::ValueKind,
};
use fret_host::{
    dock::{HostWindowId, SurfaceId},
    session::{
        ClipboardService, HostApp, HostCommand, HostConfig, HostEnvironment, HostSession,
        HostedSurface,
    },
};
use fret_render::{Color, UiSurface};
use fret_widgets::{WIDGET_TAGS, primitives::Widgets};
use winit::window::Theme;

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;

const APP_SURFACE: SurfaceId = SurfaceId::ROOT;
const STUDIO_SURFACE: SurfaceId = SurfaceId(2);
const DUAL_SURFACE: SurfaceId = SurfaceId(3);
const WINDOW_SIZE: [u32; 2] = [1220, 860];

const DATA_TABLE_TAG: CustomTagSpec = CustomTagSpec::new(
    "data_table",
    &[CustomPropSpec {
        name: "row-height",
        kind: ValueKind::Length,
        required: false,
    }],
);

const DATA_GRID_TAG: CustomTagSpec = CustomTagSpec::new(
    "data_grid",
    &[
        opt_prop("tile-width", ValueKind::Length),
        opt_prop("tile-height", ValueKind::Length),
        opt_prop("header-height", ValueKind::Length),
        opt_prop("row-heights", ValueKind::List),
        opt_prop("column-widths", ValueKind::List),
        opt_prop("overscan", ValueKind::I64),
        opt_prop("sticky-headers", ValueKind::Bool),
        opt_prop("anchor-end", ValueKind::Bool),
    ],
);

const fn opt_prop(name: &'static str, kind: ValueKind) -> CustomPropSpec {
    CustomPropSpec {
        name,
        kind,
        required: false,
    }
}

const APP_SHELL_FRET: &str = r#"
import "@fret-ui/app/gallery.fret"

theme dark color-scheme=dark {
    import "@fret-ui/app/themes/dark.fret"
}
theme light color-scheme=light {
    import "@fret-ui/app/themes/light.fret"
}
theme high-contrast {
    import "@fret-ui/app/themes/high-contrast.fret"
}

style ".showcase-root" {
    width "100%"
    height "100%"
    flex-direction column
    bg $surface.base
}
style ".showcase-bar" {
    width "100%"
    height 46
    flex-shrink 0
    align-items center
    gap $space.sm
    padding-start $space.lg
    padding-end $space.lg
    bg $surface.raised
    border-bottom-width 1
    border-color $border.subtle
}
style ".showcase-group" { align-items center; gap $space.xs; }
style ".showcase-sep" { width 1; height 20; bg $border.subtle; margin-start $space.xs; margin-end $space.xs; }
style ".showcase-pill" {
    height 28
    padding-start $space.sm
    padding-end $space.sm
    align-items center
    justify-content center
    radius $radius.sm
    bg $surface.elevated
    border-width 1
    border-color $border.default
    color $text.primary
    font-family $font.ui
    font-size $font.size-sm
    font-weight 500
    cursor pointer
}
style ".showcase-pill:hover" { border-color $border.strong; bg $accent.subtle; }
style ".showcase-pill.active" { bg $accent.primary; border-color $accent.primary; color $text.on-accent; }
style ".showcase-pill:focus-visible" { ring-color $border.focus; ring-width 2; ring-offset 1; }
style ".showcase-status" {
    width 0
    flex-grow 1
    color $text.muted
    font-family $font.mono
    font-size $font.size-sm
    wrap #false
    text-overflow ellipsis
    text-align end
}
style ".showcase-scroll" {
    width "100%"
    height 0
    flex-grow 1
    padding $space.xl
}

template Showcase {
    box id=showcase-root class=showcase-root direction="{$locale.dir}" {
        box id=showcase-bar class=showcase-bar {
            box class=showcase-group {
                button id=nav-app class=showcase-pill class:active=#true label="App (18)" on-click="showcase.view" arg="app"
                button id=nav-studio class=showcase-pill label="Studio (10)" on-click="showcase.view" arg="studio"
                button id=nav-dual class=showcase-pill label="Dual Coexistence" on-click="showcase.view" arg="dual"
            }
            box class=showcase-sep
            box class=showcase-group {
                button id=theme-dark class=showcase-pill class:active="{showcase.theme == 'dark'}" label="Dark" on-click="showcase.theme" arg="dark"
                button id=theme-light class=showcase-pill class:active="{showcase.theme == 'light'}" label="Light" on-click="showcase.theme" arg="light"
                button id=theme-hc class=showcase-pill class:active="{showcase.theme == 'high-contrast'}" label="High Contrast" on-click="showcase.theme" arg="high-contrast"
            }
            box class=showcase-sep
            button id=dir-toggle class=showcase-pill label="{$locale.dir == 'rtl' ? 'RTL' : 'LTR'}" on-click="showcase.dir"
            text id=showcase-status class=showcase-status value="{showcase.status}"
        }
        scroll_view id=showcase-scroll class=showcase-scroll {
            use "Gallery" id=gallery
        }
    }
}
"#;

const STUDIO_SHELL_FRET: &str = r#"
import "@fret-ui/studio/gallery.fret"

theme dark color-scheme=dark {
    import "@fret-ui/studio/themes/dark.fret"
}
theme light color-scheme=light {
    import "@fret-ui/studio/themes/light.fret"
}

style ".showcase-root" {
    width "100%"
    height "100%"
    flex-direction column
    bg $surface.base
}
style ".showcase-bar" {
    width "100%"
    height 42
    flex-shrink 0
    align-items center
    gap $space.sm
    padding-start $space.lg
    padding-end $space.lg
    bg $surface.raised
    border-bottom-width 1
    border-color $border.subtle
}
style ".showcase-group" { align-items center; gap $space.xs; }
style ".showcase-sep" { width 1; height 18; bg $border.subtle; margin-start $space.xs; margin-end $space.xs; }
style ".showcase-pill" {
    height 26
    padding-start $space.sm
    padding-end $space.sm
    align-items center
    justify-content center
    radius $radius.sm
    bg $surface.elevated
    border-width 1
    border-color $border.default
    color $text.primary
    font-family $font.ui
    font-size $font.size-sm
    font-weight 500
    cursor pointer
}
style ".showcase-pill:hover" { border-color $border.strong; bg $surface.hover; }
style ".showcase-pill.active" { bg $accent.primary; border-color $accent.primary; color $text.on-accent; }
style ".showcase-pill:focus-visible" { ring-color $border.focus; ring-width 2; ring-offset 1; }
style ".showcase-status" {
    width 0
    flex-grow 1
    color $text.muted
    font-family $font.mono
    font-size $font.size-sm
    wrap #false
    text-overflow ellipsis
    text-align end
}
style ".showcase-stage" {
    width "100%"
    height 0
    flex-grow 1
    padding $space.sm
}

template Showcase {
    box id=showcase-root class=showcase-root direction="{$locale.dir}" {
        box id=showcase-bar class=showcase-bar {
            box class=showcase-group {
                button id=nav-app class=showcase-pill label="App (18)" on-click="showcase.view" arg="app"
                button id=nav-studio class=showcase-pill class:active=#true label="Studio (10)" on-click="showcase.view" arg="studio"
                button id=nav-dual class=showcase-pill label="Dual Coexistence" on-click="showcase.view" arg="dual"
            }
            box class=showcase-sep
            box class=showcase-group {
                button id=theme-dark class=showcase-pill class:active="{showcase.theme != 'light'}" label="Dark" on-click="showcase.theme" arg="dark"
                button id=theme-light class=showcase-pill class:active="{showcase.theme == 'light'}" label="Light" on-click="showcase.theme" arg="light"
            }
            box class=showcase-sep
            button id=dir-toggle class=showcase-pill label="{$locale.dir == 'rtl' ? 'RTL' : 'LTR'}" on-click="showcase.dir"
            text id=showcase-status class=showcase-status value="{showcase.status}"
        }
        box id=showcase-stage class=showcase-stage {
            use "Gallery" id=gallery
        }
    }
}
"#;

const DUAL_SHELL_FRET: &str = r#"
import "@fret-ui/app/index.fret" as=app
import "@fret-ui/studio/gallery.fret" as=studio

theme dark color-scheme=dark {
    import "@fret-ui/app/themes/dark.fret" as=app
    import "@fret-ui/studio/themes/dark.fret" as=studio
}
theme light color-scheme=light {
    import "@fret-ui/app/themes/light.fret" as=app
    import "@fret-ui/studio/themes/light.fret" as=studio
}

state settings_open #true
state project_name "Atlas"
state sample_count 8

style ".showcase-root" {
    width "100%"
    height "100%"
    flex-direction column
    bg $studio::surface.base
}
style ".showcase-bar" {
    width "100%"
    height 42
    flex-shrink 0
    align-items center
    gap $studio::space.sm
    padding-start $studio::space.lg
    padding-end $studio::space.lg
    bg $studio::surface.raised
    border-bottom-width 1
    border-color $studio::border.subtle
}
style ".showcase-group" { align-items center; gap $studio::space.xs; }
style ".showcase-sep" { width 1; height 18; bg $studio::border.subtle; margin-start $studio::space.xs; margin-end $studio::space.xs; }
style ".showcase-pill" {
    height 26
    padding-start $studio::space.sm
    padding-end $studio::space.sm
    align-items center
    justify-content center
    radius $studio::radius.sm
    bg $studio::surface.elevated
    border-width 1
    border-color $studio::border.default
    color $studio::text.primary
    font-family $studio::font.ui
    font-size $studio::font.size-sm
    font-weight 500
    cursor pointer
}
style ".showcase-pill:hover" { border-color $studio::border.strong; bg $studio::surface.hover; }
style ".showcase-pill.active" { bg $studio::accent.primary; border-color $studio::accent.primary; color $studio::text.on-accent; }
style ".showcase-pill:focus-visible" { ring-color $studio::border.focus; ring-width 2; ring-offset 1; }
style ".showcase-status" {
    width 0
    flex-grow 1
    color $studio::text.muted
    font-family $studio::font.mono
    font-size $studio::font.size-sm
    wrap #false
    text-overflow ellipsis
    text-align end
}
style ".showcase-dual-stage" {
    width "100%"
    height 0
    flex-grow 1
    padding $studio::space.md
    gap $studio::space.sm
    flex-direction column
}

template Showcase {
    box id=showcase-root class=showcase-root direction="{$locale.dir}" {
        box id=showcase-bar class=showcase-bar {
            box class=showcase-group {
                button id=nav-app class=showcase-pill label="App (18)" on-click="showcase.view" arg="app"
                button id=nav-studio class=showcase-pill label="Studio (10)" on-click="showcase.view" arg="studio"
                button id=nav-dual class=showcase-pill class:active=#true label="Dual Coexistence" on-click="showcase.view" arg="dual"
            }
            box class=showcase-sep
            box class=showcase-group {
                button id=theme-dark class=showcase-pill class:active="{showcase.theme != 'light'}" label="Dark" on-click="showcase.theme" arg="dark"
                button id=theme-light class=showcase-pill class:active="{showcase.theme == 'light'}" label="Light" on-click="showcase.theme" arg="light"
            }
            box class=showcase-sep
            button id=dir-toggle class=showcase-pill label="{$locale.dir == 'rtl' ? 'RTL' : 'LTR'}" on-click="showcase.dir"
            text id=showcase-status class=showcase-status value="{showcase.status}"
        }
        box id=dual-stage class=showcase-dual-stage {
            use "app::Dialog" id=settings open="{settings_open}" title="Project settings" description="App (36px) modal inside Studio (28px). Press Esc or Cancel to explore Studio." trigger_label="Open App Settings Dialog…" on_open="preview.settings.open" on_close="preview.settings.close" on_confirm="preview.settings.save" {
                slot body id=settings-form {
                    use "app::Input" id=settings-name label="Project name" description="Used for the project and export folder." value="{project_name}"
                    use "app::NumberField" id=settings-samples label="Samples" value="{sample_count}" min=1 max=64
                }
            }
            box id=dual-studio-wrap width="100%" height=0 min-height=0 flex-grow=1 {
                use "studio::Gallery" id=studio-content
            }
        }
    }
}
"#;

struct RegistryAssets {
    files: BTreeMap<String, Arc<[u8]>>,
}

impl RegistryAssets {
    fn load(registries_dir: &Path) -> Result<Self> {
        let mut files = BTreeMap::new();
        for (pkg, folder) in [
            ("@fret-ui/app", registries_dir.join("fret-ui-app")),
            ("@fret-ui/studio", registries_dir.join("fret-ui-studio")),
        ] {
            collect_fret_files(&folder, &folder, pkg, &mut files)?;
        }
        files.insert(
            "app_showcase.fret".into(),
            Arc::from(APP_SHELL_FRET.as_bytes()),
        );
        files.insert(
            "studio_showcase.fret".into(),
            Arc::from(STUDIO_SHELL_FRET.as_bytes()),
        );
        files.insert(
            "dual_showcase.fret".into(),
            Arc::from(DUAL_SHELL_FRET.as_bytes()),
        );
        Ok(Self { files })
    }

    fn blueprint(&mut self, uri: &str) -> Result<UiBlueprint> {
        let uri = AssetUri::new(uri)?;
        match load_blueprint(self, &uri)? {
            LoadOutcome::Ready(blueprint) => Ok(blueprint),
            LoadOutcome::Pending { uris, .. } => Err(format!("pending assets: {uris:?}").into()),
        }
    }
}

impl AssetProvider for RegistryAssets {
    fn fetch(&mut self, uri: &str) -> AssetStatus {
        match self.files.get(uri) {
            Some(bytes) => AssetStatus::Ready {
                bytes: AssetBytes::Shared(Arc::clone(bytes)),
                rev: 1,
            },
            None => AssetStatus::NotFound,
        }
    }

    fn revision(&self, uri: &str) -> Option<u64> {
        self.files.contains_key(uri).then_some(1)
    }
}

fn collect_fret_files(
    root: &Path,
    dir: &Path,
    pkg: &str,
    files: &mut BTreeMap<String, Arc<[u8]>>,
) -> Result<()> {
    for entry in
        fs::read_dir(dir).map_err(|error| format!("could not read {}: {error}", dir.display()))?
    {
        let path = entry?.path();
        if path.is_dir() {
            collect_fret_files(root, &path, pkg, files)?;
        } else if path.extension().and_then(|ext| ext.to_str()) == Some("fret") {
            let rel = path
                .strip_prefix(root)?
                .to_string_lossy()
                .replace('\\', "/");
            files.insert(format!("{pkg}/{rel}"), Arc::from(fs::read(&path)?));
        }
    }
    Ok(())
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

fn initial_log_rows() -> Vec<UiValue> {
    [
        ("one", "09:41:02", "info", "Info", "Scene loaded"),
        ("two", "09:41:03", "warning", "Warn", "Texture pack offline"),
        ("three", "09:41:04", "info", "Info", "Using local preview"),
    ]
    .into_iter()
    .map(|(id, time, level, level_label, message)| {
        record([
            ("id", text(id)),
            ("time", text(time)),
            ("level", text(level)),
            ("level_label", text(level_label)),
            ("message", text(message)),
        ])
    })
    .collect()
}

fn seed_gallery_store() -> DataStore {
    let mut store = DataStore::new();
    set_str(&mut store, "showcase.theme", "dark");
    set_str(
        &mut store,
        "showcase.status",
        "Interactive showcase — click any control or switch view/theme/RTL",
    );
    set_list(
        &mut store,
        "gallery.quality_options",
        ["Draft", "Balanced", "High"].map(text),
    );
    set_list(
        &mut store,
        "gallery.menu_items",
        [
            ("duplicate", "Duplicate", "D", false),
            ("export", "Export", "E", false),
            ("archive", "Archive", "A", true),
        ]
        .map(|(id, label, shortcut, disabled)| {
            record([
                ("id", text(id)),
                ("label", text(label)),
                ("shortcut", text(shortcut)),
                ("disabled", UiValue::Bool(disabled)),
            ])
        }),
    );
    set_list(
        &mut store,
        "gallery.tabs",
        [
            (
                "overview",
                "Overview",
                "Inspect the current project and its recent exports.",
            ),
            ("history", "History", "Review changes to your workspace."),
        ]
        .map(|(id, label, content)| {
            record([
                ("id", text(id)),
                ("label", text(label)),
                ("content", text(content)),
            ])
        }),
    );
    set_list(
        &mut store,
        "gallery.accordion",
        [
            (
                "preview",
                "Export options",
                "PNG previews use the current display profile.",
            ),
            (
                "metadata",
                "Metadata",
                "The project name is added to exported previews.",
            ),
        ]
        .map(|(id, label, content)| {
            record([
                ("id", text(id)),
                ("label", text(label)),
                ("content", text(content)),
            ])
        }),
    );
    set_list(
        &mut store,
        "gallery.exports",
        [
            ("review", "Review.png", "Ready"),
            ("draft", "Draft.jpeg", "Saved"),
        ]
        .map(|(id, name, status)| {
            record([
                ("id", text(id)),
                (
                    "cells",
                    UiValue::List(
                        [
                            record([("id", text("name")), ("label", text(name))]),
                            record([("id", text("status")), ("label", text(status))]),
                        ]
                        .into(),
                    ),
                ),
            ])
        }),
    );
    set_list(
        &mut store,
        "gallery.dock_tabs",
        [
            ("scene", "Scene", true, "Close Scene"),
            ("timeline", "Timeline", false, ""),
        ]
        .map(|(id, label, closable, close_label)| {
            record([
                ("id", text(id)),
                ("label", text(label)),
                ("closable", UiValue::Bool(closable)),
                ("close_label", text(close_label)),
            ])
        }),
    );
    set_list(
        &mut store,
        "gallery.tools",
        [("move", "Move"), ("rotate", "Rotate"), ("scale", "Scale")]
            .map(|(id, label)| record([("id", text(id)), ("label", text(label))])),
    );
    set_str(&mut store, "gallery.active_tool", "move");
    set_list(
        &mut store,
        "gallery.outliner",
        [record([
            ("id", text("scene")),
            ("label", text("Scene root")),
            (
                "children",
                UiValue::List(
                    [
                        ("camera", "Camera Rig"),
                        ("key", "Key light"),
                        ("stage", "Stage"),
                    ]
                    .map(|(id, label)| record([("id", text(id)), ("label", text(label))]))
                    .into_iter()
                    .collect(),
                ),
            ),
        ])],
    );
    set_list(&mut store, "gallery.outliner_selection", [text("camera")]);
    set_list(&mut store, "gallery.outliner_expanded", [text("scene")]);
    set_list(&mut store, "gallery.log", initial_log_rows());
    store
}

fn custom_tags() -> Vec<CustomTagSpec> {
    WIDGET_TAGS
        .iter()
        .copied()
        .chain([DATA_TABLE_TAG, DATA_GRID_TAG])
        .collect()
}

fn mount_showcase(
    blueprint: UiBlueprint,
    tags: &[CustomTagSpec],
    mono: Option<&Blob<u8>>,
) -> Result<(HostedSurface, MountedBlueprint)> {
    let mut tree = UiTree::new();
    let mut store = seed_gallery_store();
    let compiled = blueprint.compile(tags)?;
    let mount = compiled.mount(
        &mut tree,
        &mut store,
        "Showcase",
        MountOptions {
            track_changes: true,
            ..Default::default()
        },
    )?;
    let mut ui = HostedSurface::new(tree, store, Widgets::default(), mount.root());
    let fonts = ui.text.font_collection_mut();
    let sans = fonts.register_fonts(Blob::new(Arc::new(ttf_noto_sans::REGULAR)), None);
    fonts.set_generic_families(GenericFamily::SansSerif, sans.into_iter().map(|(id, _)| id));
    if let Some(mono) = mono {
        let mono_ids = fonts.register_fonts(mono.clone(), None);
        fonts.set_generic_families(
            GenericFamily::Monospace,
            mono_ids.into_iter().map(|(id, _)| id),
        );
    }
    Ok((ui, mount))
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
    theme: GalleryTheme,
    applied_app_hc: bool,
    rtl: bool,
    status: String,
    swatch_index: usize,
    log_cleared: bool,
}

impl GalleryApp {
    fn sync_shared_paths(&mut self, id: SurfaceId, ui: &mut HostedSurface) {
        set_str(&mut ui.store, "showcase.theme", self.theme.name());
        set_str(&mut ui.store, "showcase.status", &self.status);
        if id == APP_SURFACE {
            let want_hc = self.theme == GalleryTheme::HighContrast;
            if want_hc != self.applied_app_hc
                && let Some(mount) = self.mounts.get_mut(&APP_SURFACE)
            {
                let overrides = want_hc.then(|| "high-contrast".into());
                if mount
                    .set_themes(&mut ui.tree, &mut ui.store, overrides)
                    .is_ok()
                {
                    self.applied_app_hc = want_hc;
                }
            }
        }
    }

    fn set_local(&self, id: SurfaceId, store: &mut DataStore, name: &str, value: UiValue) {
        if let Some(mount) = self.mounts.get(&id) {
            let qualified = mount.namespace().qualify(name);
            if let Some(path) = store.find_path(&qualified) {
                let _ = store.set(path, value);
            }
        }
    }

    fn toggle_local_bool(&self, id: SurfaceId, store: &mut DataStore, name: &str) -> bool {
        let Some(mount) = self.mounts.get(&id) else {
            return false;
        };
        let qualified = mount.namespace().qualify(name);
        let Some(path) = store.find_path(&qualified) else {
            return false;
        };
        let next = !matches!(store.get(path), Some(UiValue::Bool(true)));
        let _ = store.set(path, UiValue::Bool(next));
        next
    }
}

impl HostApp for GalleryApp {
    fn frame_mounts(&mut self, id: SurfaceId) -> impl Iterator<Item = &mut MountedBlueprint> {
        self.mounts.get_mut(&id).into_iter()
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
        _screen: UiSurface,
        _dt: f32,
    ) -> fret_host::session::FrameRequests {
        self.sync_shared_paths(id, ui);
        Default::default()
    }

    fn on_actions(
        &mut self,
        id: SurfaceId,
        ui: &mut HostedSurface,
        _event: Option<&InputEvent>,
        _response: &mut InputResponse,
        clipboard: &mut ClipboardService,
    ) -> Vec<HostCommand> {
        let mut commands = Vec::new();
        for action in ui.store.drain_actions(&mut ui.tree) {
            let UiAction::Trigger {
                action: action_id,
                payload,
                ..
            } = action
            else {
                continue;
            };
            let Some(name) = ui.store.action_interner().resolve(action_id) else {
                continue;
            };
            let arg = payload.as_ref().and_then(UiValue::as_str).unwrap_or("");
            match name {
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
                    self.set_local(id, &mut ui.store, "export_open", UiValue::Bool(true));
                    self.status = "Opened Export Dialog".into();
                }
                "gallery.export.cancel" => {
                    self.set_local(id, &mut ui.store, "export_open", UiValue::Bool(false));
                    self.status = "Export Dialog cancelled".into();
                }
                "gallery.export.confirm" => {
                    self.set_local(id, &mut ui.store, "export_open", UiValue::Bool(false));
                    self.status = "Export confirmed!".into();
                }
                "gallery.draft.show" => {
                    let open = self.toggle_local_bool(id, &mut ui.store, "draft_open");
                    self.status = format!("Popover -> {}", if open { "open" } else { "closed" });
                }
                "gallery.menu.select" => {
                    self.set_local(id, &mut ui.store, "menu_selection", text(arg));
                    self.status = format!("Menu action: {arg}");
                }
                "gallery.apply" => {
                    self.status = "Applied workspace settings".into();
                }
                "fret-ui-app.command.execute" => {
                    self.status = "Executed palette command".into();
                }
                "preview.settings.open" => {
                    self.set_local(id, &mut ui.store, "settings_open", UiValue::Bool(true));
                    self.status = "Opened App Dialog inside Studio window".into();
                }
                "preview.settings.close" => {
                    self.set_local(id, &mut ui.store, "settings_open", UiValue::Bool(false));
                    self.status = "Closed App Dialog".into();
                }
                "preview.settings.save" => {
                    self.set_local(id, &mut ui.store, "settings_open", UiValue::Bool(false));
                    self.status = "Saved App Dialog settings".into();
                }
                "fret-ui-studio.property.reset" => {
                    let key = if id == DUAL_SURFACE {
                        "studio::studio_exposure"
                    } else {
                        "studio_exposure"
                    };
                    self.set_local(id, &mut ui.store, key, UiValue::F64(0.80));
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
                    self.swatch_index = (self.swatch_index + 1) % SWATCHES.len();
                    let (label, [r, g, b, a]) = SWATCHES[self.swatch_index];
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
                    self.status = format!("Selected asset: {arg}");
                }
                "fret-ui-studio.console.clear" => {
                    self.log_cleared = !self.log_cleared;
                    if self.log_cleared {
                        set_list(&mut ui.store, "gallery.log", []);
                        self.status = "Cleared Diagnostics log (click again to restore)".into();
                    } else {
                        set_list(&mut ui.store, "gallery.log", initial_log_rows());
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
            self.sync_shared_paths(id, ui);
        }
        commands
    }

    fn on_error(&mut self, _window: HostWindowId, error: &str) {
        eprintln!("Fret gallery error: {error}");
    }
}

fn registries_dir() -> PathBuf {
    std::env::var_os("FRET_REGISTRIES_DIR").map_or_else(
        || Path::new(env!("CARGO_MANIFEST_DIR")).join("../../registries"),
        PathBuf::from,
    )
}

fn load_mono_font() -> Option<Blob<u8>> {
    let path = Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../kits/fret-test/tests/fixtures/FiraMono-subset.ttf");
    fs::read(path).ok().map(|bytes| Blob::new(Arc::new(bytes)))
}

fn build_all() -> Result<(GalleryApp, [(SurfaceId, HostedSurface); 3])> {
    let mut assets = RegistryAssets::load(&registries_dir())?;
    let tags = custom_tags();
    let mono = load_mono_font();
    let (app_ui, app_mount) =
        mount_showcase(assets.blueprint("app_showcase.fret")?, &tags, mono.as_ref())?;
    let (studio_ui, studio_mount) = mount_showcase(
        assets.blueprint("studio_showcase.fret")?,
        &tags,
        mono.as_ref(),
    )?;
    let (dual_ui, dual_mount) = mount_showcase(
        assets.blueprint("dual_showcase.fret")?,
        &tags,
        mono.as_ref(),
    )?;

    let mut mounts = BTreeMap::new();
    mounts.insert(APP_SURFACE, app_mount);
    mounts.insert(STUDIO_SURFACE, studio_mount);
    mounts.insert(DUAL_SURFACE, dual_mount);
    let app = GalleryApp {
        mounts,
        theme: GalleryTheme::Dark,
        applied_app_hc: false,
        rtl: false,
        status: "Interactive showcase — click any control or switch view/theme/RTL".into(),
        swatch_index: 0,
        log_cleared: false,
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

fn run_headless(mut app: GalleryApp, mut surfaces: [(SurfaceId, HostedSurface); 3]) -> Result<()> {
    let instance = wgpu::Instance::default();
    let adapter = pollster::block_on(instance.request_adapter(&Default::default()))?;
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default()))?;
    let mut renderer = fret_wgpu::WgpuUiRenderer::new(&device, &adapter)?;
    let target = fret_wgpu::PassTargetKey::new(wgpu::TextureFormat::Rgba8UnormSrgb);
    let screen = UiSurface::Offscreen {
        width: WINDOW_SIZE[0] as f32,
        height: WINDOW_SIZE[1] as f32,
        scale_factor: 1.0,
    };
    for (id, ui) in &mut surfaces {
        for (theme, rtl) in [
            (GalleryTheme::Dark, false),
            (GalleryTheme::Light, false),
            (GalleryTheme::Dark, true),
        ] {
            app.theme = theme;
            app.rtl = rtl;
            let scheme = match theme.system_theme() {
                Theme::Dark => "dark",
                Theme::Light => "light",
            };
            let p = ui
                .store
                .path_with_origin("$env.color-scheme", fret_data::PathOrigin::Token);
            let _ = ui.store.set(p, text(scheme));
            ui.store.set_system_locale(
                Some(if rtl { "ar" } else { "en-US" }),
                if rtl {
                    fret_core::layout::Direction::Rtl
                } else {
                    fret_core::layout::Direction::Ltr
                },
            );
            app.sync_shared_paths(*id, ui);
            let input = fret_data::frame::SurfaceFrameInput::new(
                ui.root,
                fret_core::layout::ViewportMetrics::new(screen.logical_size().into()),
                1.0,
                0.0,
            );
            ui.step_with_app(*id, input, &mut app)?;
            let mut pass = renderer.create_pass_state();
            let stats = renderer.prepare_with_resolver(
                &mut pass,
                &queue,
                ui.draw_list(),
                target,
                screen,
                &ui.text,
            )?;
            if stats.draw_calls == 0 {
                return Err(format!("surface {id:?} rendered zero draw calls").into());
            }
        }
    }
    println!("GALLERY_HEADLESS_OK (App 18, Studio 10, Dual Coexistence x Dark/Light/RTL)");
    Ok(())
}

fn main() -> Result<()> {
    let headless = std::env::args().skip(1).any(|arg| arg == "--headless");
    let (app, surfaces) = build_all()?;
    if headless {
        return run_headless(app, surfaces);
    }
    let [(_, app_ui), (studio_id, studio_ui), (dual_id, dual_ui)] = surfaces;
    let mut host = HostSession::new(
        HostConfig::new(
            "Fret Official Component Gallery (App + Studio + Dual)",
            WINDOW_SIZE[0],
            WINDOW_SIZE[1],
        ),
        app_ui,
    );
    if !host.add_tab(studio_id, studio_ui, KeepLifecycle::Keep)
        || !host.add_tab(dual_id, dual_ui, KeepLifecycle::Keep)
    {
        return Err("could not register gallery views".into());
    }
    host.run(app)?;
    Ok(())
}
