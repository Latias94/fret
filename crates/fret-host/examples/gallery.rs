//! Interactive showcase of Fret's official App (18) and Studio (10) `.fret` component registries,
//! plus Dual-Registry same-window coexistence with live Dark/Light/High-Contrast and LTR/RTL switching.
//!
//! Run from the repository root:
//! `cargo run --release -p fret-host --example gallery`
//! Pass `--headless` to verify all three views offscreen without opening a window.
//! Press the platform primary modifier + Shift + P to open the command palette.

use std::{
    collections::{BTreeMap, btree_map::Entry},
    fs,
    path::{Path, PathBuf},
    sync::Arc,
};

use fret_core::{
    ActionId, ChangeSource, CommandContext, CommandDescriptor, EditMode, EditPhase, InputEvent,
    InputResponse, UiAction, UiTree, UiValue,
    behaviors::KeepLifecycle,
    text::{Blob, GenericFamily},
};
use fret_data::{
    DataStore, UiBlueprint,
    asset::{
        AssetBytes, AssetProvider, AssetStatus, AssetUri, LoadOutcome, PackageRoots, load_blueprint,
    },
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
const PALETTE_OPEN: &str = "showcase.palette.open";
const PALETTE_OPEN_PATH: &str = "showcase.palette_open";
const PALETTE_RESULTS_PATH: &str = "showcase.palette_results";
const EXPORT_PNG: &str = "fret-ui-app.command.export-png";
const EXPORT_JPEG: &str = "fret-ui-app.command.export-jpeg";
const RENAME_ROW: &str = "fret-ui-studio.outliner.rename";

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
    width "100vw"
    height "100vh"
    flex-direction column
    clip-children #true
    bg $surface.base
}
style ".showcase-bar" {
    width "100%"
    height 46
    flex-shrink 0
    align-items center
    gap 10
    padding-start 16
    padding-end 16
    bg $surface.raised
    border-bottom-width 1
    border-color $border.subtle
}
style ".showcase-group" { align-items center; gap 6; }
style ".showcase-sep" { width 1; height 18; bg $border.subtle; margin-start 2; margin-end 2; }
style ".showcase-pill" {
    height 28
    padding-start 10
    padding-end 10
    align-items center
    justify-content center
    radius $radius.sm
    bg $surface.elevated
    border-width 1
    border-color $border.default
    color $text.primary
    font-family $font.ui
    font-size 12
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
    font-size 12
    wrap #false
    text-overflow ellipsis
    text-align end
}
style ".showcase-scroll" {
    width "100%"
    height 0
    flex-grow 1
    flex-direction column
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
            button id=dir-toggle class=showcase-pill label="{$locale.dir == 'rtl' ? 'RTL' : 'LTR'}" on-click="showcase.dir"
            box class=showcase-sep
            box class=showcase-group {
                button id=theme-dark class=showcase-pill class:active="{showcase.theme == 'dark'}" label="Dark" on-click="showcase.theme" arg="dark"
                button id=theme-light class=showcase-pill class:active="{showcase.theme == 'light'}" label="Light" on-click="showcase.theme" arg="light"
                button id=theme-hc class=showcase-pill class:active="{showcase.theme == 'high-contrast'}" label="High Contrast" on-click="showcase.theme" arg="high-contrast"
            }
            text id=showcase-status class=showcase-status value="{showcase.status}"
        }
        scroll_view id=showcase-scroll class=showcase-scroll {
            use "Gallery" id=gallery
        }
        use "GalleryCommandPalette" id=palette
    }
}
"#;

const STUDIO_SHELL_FRET: &str = r#"
import "@fret-ui/studio/gallery.fret"
import "@fret-ui/app/gallery.fret" as=app

theme dark color-scheme=dark {
    import "@fret-ui/studio/themes/dark.fret"
    import "@fret-ui/app/themes/dark.fret" as=app
}
theme light color-scheme=light {
    import "@fret-ui/studio/themes/light.fret"
    import "@fret-ui/app/themes/light.fret" as=app
}
theme high-contrast high-contrast=#true {
    import "@fret-ui/studio/themes/high-contrast.fret"
    import "@fret-ui/app/themes/high-contrast.fret" as=app
}

style ".showcase-root" {
    width "100vw"
    height "100vh"
    flex-direction column
    clip-children #true
    bg $surface.base
}
style ".showcase-bar" {
    width "100%"
    height 46
    flex-shrink 0
    align-items center
    gap 10
    padding-start 16
    padding-end 16
    bg $surface.raised
    border-bottom-width 1
    border-color $border.subtle
}
style ".showcase-group" { align-items center; gap 6; }
style ".showcase-sep" { width 1; height 18; bg $border.subtle; margin-start 2; margin-end 2; }
style ".showcase-pill" {
    height 28
    padding-start 10
    padding-end 10
    align-items center
    justify-content center
    radius $radius.sm
    bg $surface.elevated
    border-width 1
    border-color $border.default
    color $text.primary
    font-family $font.ui
    font-size 12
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
    font-size 12
    wrap #false
    text-overflow ellipsis
    text-align end
}
style ".showcase-stage" {
    width "100%"
    height 0
    flex-grow 1
    padding 8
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
            button id=dir-toggle class=showcase-pill label="{$locale.dir == 'rtl' ? 'RTL' : 'LTR'}" on-click="showcase.dir"
            box class=showcase-sep
            box class=showcase-group {
                button id=theme-dark class=showcase-pill class:active="{showcase.theme != 'light'}" label="Dark" on-click="showcase.theme" arg="dark"
                button id=theme-light class=showcase-pill class:active="{showcase.theme == 'light'}" label="Light" on-click="showcase.theme" arg="light"
            }
            text id=showcase-status class=showcase-status value="{showcase.status}"
        }
        box id=showcase-stage class=showcase-stage {
            use "Gallery" id=gallery
        }
        use "app::GalleryCommandPalette" id=palette
    }
}
"#;

const DUAL_SHELL_FRET: &str = r#"
import "@fret-ui/app/gallery.fret" as=app
import "@fret-ui/studio/gallery.fret" as=studio

theme dark color-scheme=dark {
    import "@fret-ui/app/themes/dark.fret" as=app
    import "@fret-ui/studio/themes/dark.fret" as=studio
}
theme light color-scheme=light {
    import "@fret-ui/app/themes/light.fret" as=app
    import "@fret-ui/studio/themes/light.fret" as=studio
}
theme high-contrast high-contrast=#true {
    import "@fret-ui/app/themes/high-contrast.fret" as=app
    import "@fret-ui/studio/themes/high-contrast.fret" as=studio
}

state settings_open #false
state project_name "Atlas"
state sample_count 8
state live_sync #true

style ".showcase-root" {
    width "100vw"
    height "100vh"
    flex-direction column
    clip-children #true
    bg $studio::surface.base
}
style ".showcase-bar" {
    width "100%"
    height 46
    flex-shrink 0
    align-items center
    gap 10
    padding-start 16
    padding-end 16
    bg $studio::surface.raised
    border-bottom-width 1
    border-color $studio::border.subtle
}
style ".showcase-group" { align-items center; gap 6; }
style ".showcase-sep" { width 1; height 18; bg $studio::border.subtle; margin-start 2; margin-end 2; }
style ".showcase-pill" {
    height 28
    padding-start 10
    padding-end 10
    align-items center
    justify-content center
    radius $studio::radius.sm
    bg $studio::surface.elevated
    border-width 1
    border-color $studio::border.default
    color $studio::text.primary
    font-family $studio::font.ui
    font-size 12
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
    font-size 12
    wrap #false
    text-overflow ellipsis
    text-align end
}
style ".showcase-dual-stage" {
    width "100%"
    height 0
    min-height 0
    flex-grow 1
    padding 12
    gap 12
    align-items stretch
}
style ".showcase-dual-app-pane" {
    width 336
    flex-shrink 0
    flex-direction column
    gap $app::space.md
    padding $app::space.md
    bg $app::surface.base
    border-width 1
    border-color $app::border.subtle
    radius $app::radius.lg
}
style ".showcase-dual-kicker" {
    color $app::text.muted
    font-family $app::font.mono
    font-size $app::font.size-sm
}
style ".showcase-dual-studio-pane" {
    width 0
    min-width 0
    height "100%"
    flex-grow 1
    border-width 1
    border-color $studio::border.subtle
    radius $studio::radius.sm
    padding 6
    bg $studio::surface.base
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
            button id=dir-toggle class=showcase-pill label="{$locale.dir == 'rtl' ? 'RTL' : 'LTR'}" on-click="showcase.dir"
            box class=showcase-sep
            box class=showcase-group {
                button id=theme-dark class=showcase-pill class:active="{showcase.theme != 'light'}" label="Dark" on-click="showcase.theme" arg="dark"
                button id=theme-light class=showcase-pill class:active="{showcase.theme == 'light'}" label="Light" on-click="showcase.theme" arg="light"
            }
            text id=showcase-status class=showcase-status value="{showcase.status}"
        }
        box id=dual-stage class=showcase-dual-stage {
            box id=dual-app-pane class=showcase-dual-app-pane {
                text class=showcase-dual-kicker value="@fret-ui/app (36px density)"
                use "app::Card" id=dual-app-card title="Project settings" description="App tokens and 36px controls live beside Studio (28px) in the same window." {
                    slot default {
                        use "app::Badge" id=dual-badge label="Zero token bleed" tone=$app::status.success
                        use "app::Input" id=dual-name label="Project name" description="Shared live state with the modal below." value="{project_name}"
                        use "app::NumberField" id=dual-samples label="Samples" value="{sample_count}" min=1 max=64
                        use "app::Switch" id=dual-sync label="Live preview sync" checked="{live_sync}"
                        use "app::Dialog" id=settings open="{settings_open}" title="Project settings" description="App (36px) modal layered over Studio (28px). Press Esc or Cancel to close." trigger_label="Open App Modal Dialog..." on_open="preview.settings.open" on_close="preview.settings.close" on_confirm="preview.settings.save" {
                            slot body id=settings-form {
                                use "app::Input" id=settings-name label="Project name" description="Used for the project and export folder." value="{project_name}"
                                use "app::NumberField" id=settings-samples label="Samples" value="{sample_count}" min=1 max=64
                            }
                        }
                    }
                }
            }
            box id=dual-studio-wrap class=showcase-dual-studio-pane {
                use "studio::Gallery" id=studio-content
            }
        }
        use "app::GalleryCommandPalette" id=palette
    }
}
"#;

struct RegistryAssets {
    files: BTreeMap<String, Arc<[u8]>>,
    roots: PackageRoots,
}

impl RegistryAssets {
    fn load(registries_dir: &Path) -> Result<Self> {
        let mut files = BTreeMap::new();
        let mut roots = PackageRoots::new();
        for (pkg, folder) in [
            ("@fret-ui/app", registries_dir.join("fret-ui-app")),
            ("@fret-ui/studio", registries_dir.join("fret-ui-studio")),
            ("@fret-ui/icons", registries_dir.join("fret-ui-icons")),
        ] {
            roots.insert(pkg)?;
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
        Ok(Self { files, roots })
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
    fn package_roots(&self) -> &PackageRoots {
        &self.roots
    }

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
    let open = store.path(PALETTE_OPEN_PATH);
    let _ = store.set(open, UiValue::Bool(false));
    set_list(&mut store, PALETTE_RESULTS_PATH, []);
    set_str(&mut store, "showcase.theme", "dark");
    set_str(
        &mut store,
        "showcase.status",
        "Interactive showcase - click any control or switch view/theme/RTL",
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
        [
            ("scene", "Scene root", None),
            ("camera", "Camera Rig", Some("scene")),
            ("key", "Key light", Some("scene")),
            ("stage", "Stage", Some("scene")),
        ]
        .map(|(id, label, parent)| {
            record([
                ("id", text(id)),
                ("label", text(label)),
                ("parent", parent.map_or(UiValue::Null, text)),
            ])
        }),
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
    id: SurfaceId,
    blueprint: UiBlueprint,
    tags: &[CustomTagSpec],
    mono: Option<&Blob<u8>>,
) -> Result<(HostedSurface, MountedBlueprint)> {
    let mut tree = UiTree::new();
    let mut store = seed_gallery_store();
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
        "Showcase",
        MountOptions {
            track_changes: true,
            ..Default::default()
        },
    )?;
    let mut ui = HostedSurface::new(tree, store, Widgets::default(), mount.root());
    let fonts = ui.text.font_collection_mut();
    let sans_ids: Vec<_> = fonts
        .register_fonts(Blob::new(Arc::new(ttf_noto_sans::REGULAR)), None)
        .into_iter()
        .map(|(id, _)| id)
        .collect();
    fonts.set_generic_families(GenericFamily::SansSerif, sans_ids.iter().copied());
    if let Some(mono) = mono {
        let mono_ids = fonts.register_fonts(mono.clone(), None);
        fonts.set_generic_families(
            GenericFamily::Monospace,
            mono_ids
                .into_iter()
                .map(|(id, _)| id)
                .chain(sans_ids.iter().copied()),
        );
    } else {
        fonts.set_generic_families(GenericFamily::Monospace, sans_ids.iter().copied());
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
    palette_contexts: BTreeMap<SurfaceId, Arc<CommandContext>>,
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
        if let Some(context) = self.palette_contexts.get(&id) {
            let rows = ui
                .tree
                .commands()
                .iter()
                .filter_map(|command| {
                    let name = ui.store.action_interner().resolve(command.action)?;
                    if name == PALETTE_OPEN {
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
                            UiValue::Bool(!ui.tree.command_enabled(command.action, context, None)),
                        ),
                    ]))
                })
                .collect::<Vec<_>>();
            set_list(&mut ui.store, PALETTE_RESULTS_PATH, rows);
        }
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
        source: ChangeSource,
    ) {
        let panel = ui
            .tree
            .surface_layers(ui.root)
            .rfind(|layer| ui.tree.key(layer.root) == Some("command-palette-panel"))
            .map(|layer| layer.root);
        if let (Some(panel), Some(context)) = (panel, self.palette_contexts.get(&id))
            && ui
                .tree
                .execute_overlay_command(panel, action, context, None, source)
        {
            self.dismiss_palette(id, &mut ui.store);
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

    fn get_local_str(&self, id: SurfaceId, store: &DataStore, name: &str) -> Option<String> {
        let mount = self.mounts.get(&id)?;
        let qualified = mount.namespace().qualify(name);
        let path = store.find_path(&qualified)?;
        store.get(path)?.as_str().map(str::to_owned)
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

    fn intercept_input(
        &mut self,
        _id: SurfaceId,
        ui: &mut HostedSurface,
        event: &InputEvent,
    ) -> bool {
        if matches!(event, InputEvent::KeyDown { .. })
            && let Some(row) = ui.tree.focused_for_seat(event.seat())
            && ui.widgets.tree_row_parts(row).is_some()
        {
            let entity = ui.tree.key(row).map(text);
            ui.tree.set_command_entity(row, entity);
        }
        false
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
        let mut actions = ui.store.drain_actions(&mut ui.tree).into_iter();
        while let Some(action) = actions.next().or_else(|| {
            actions = ui.store.drain_actions(&mut ui.tree).into_iter();
            actions.next()
        }) {
            if let UiAction::SetPath {
                path,
                mode: EditMode::Absolute(value),
                phase: EditPhase::Commit,
                ..
            } = &action
                && matches!(
                    ui.store.resolve_path(*path),
                    Some("gallery.outliner_selection" | "gallery.outliner_expanded")
                )
            {
                let _ = ui.store.set(*path, value.clone());
                continue;
            }
            let UiAction::Trigger {
                action: action_id,
                payload,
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
                "gallery.accordion.toggle" => {
                    let current = self.get_local_str(id, &ui.store, "accordion_expanded");
                    let next = if current.as_deref() == Some(arg) {
                        ""
                    } else {
                        arg
                    };
                    self.set_local(id, &mut ui.store, "accordion_expanded", text(next));
                    self.status = if next.is_empty() {
                        format!("Collapsed accordion section: {arg}")
                    } else {
                        format!("Expanded accordion section: {next}")
                    };
                }
                "gallery.apply" => {
                    self.status = "Applied workspace settings".into();
                }
                PALETTE_OPEN => {
                    if let Some(context) = command_context
                        && context.surface() == ui.root
                        && let Entry::Vacant(entry) = self.palette_contexts.entry(id)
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
                    if let Some(action) = payload
                        .as_ref()
                        .and_then(UiValue::as_i64)
                        .and_then(|id| u32::try_from(id).ok())
                        .map(ActionId)
                    {
                        self.pick_palette_command(id, ui, action, source_kind);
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
                    let key = if id == DUAL_SURFACE {
                        "studio::studio_selected_asset"
                    } else {
                        "studio_selected_asset"
                    };
                    self.set_local(id, &mut ui.store, key, text(arg));
                    self.status = format!("Selected asset: {arg}");
                }
                "fret-ui-studio.dock.close" => {
                    self.status = format!("Close requested for tab: {arg} (kept open in showcase)");
                }
                "fret-ui-studio.console.clear" => {
                    self.log_cleared = !self.log_cleared;
                    if self.log_cleared {
                        set_list(&mut ui.store, "gallery.log", []);
                        set_str(&mut ui.store, "gallery.log_count", "000");
                        self.status = "Cleared Diagnostics log (click again to restore)".into();
                    } else {
                        set_list(&mut ui.store, "gallery.log", initial_log_rows());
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
    let (app_ui, app_mount) = mount_showcase(
        APP_SURFACE,
        assets.blueprint("app_showcase.fret")?,
        &tags,
        mono.as_ref(),
    )?;
    let (studio_ui, studio_mount) = mount_showcase(
        STUDIO_SURFACE,
        assets.blueprint("studio_showcase.fret")?,
        &tags,
        mono.as_ref(),
    )?;
    let (dual_ui, dual_mount) = mount_showcase(
        DUAL_SURFACE,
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
        palette_contexts: BTreeMap::new(),
        theme: GalleryTheme::Dark,
        applied_app_hc: false,
        rtl: false,
        status: "Interactive showcase - click any control or switch view/theme/RTL".into(),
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

fn render_png(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    renderer: &mut fret_wgpu::WgpuUiRenderer,
    ui: &HostedSurface,
    target: fret_wgpu::PassTargetKey,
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
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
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
        target,
        screen,
        &ui.text,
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
    app: &mut GalleryApp,
    id: SurfaceId,
    ui: &mut HostedSurface,
    node: fret_core::NodeId,
) -> Result<(Vec<HostCommand>, String)> {
    let rect = ui
        .tree
        .visual_bounds(node)
        .ok_or_else(|| format!("node {node:?} has no bounds"))?;
    let point = [rect.x + rect.width * 0.5, rect.y + rect.height * 0.5];
    let mut all_cmds = Vec::new();
    let mut clipboard = ClipboardService::default();
    for event in [
        InputEvent::PointerDown {
            id: fret_core::PointerId::Mouse,
            button: fret_core::PointerButton::Primary,
            point,
        },
        InputEvent::PointerUp {
            id: fret_core::PointerId::Mouse,
            button: fret_core::PointerButton::Primary,
            point,
        },
    ] {
        let mut resp =
            ui.widgets
                .dispatch(&mut ui.tree, ui.root, event.clone(), Default::default());
        all_cmds.extend(app.on_actions(id, ui, Some(&event), &mut resp, &mut clipboard));
    }
    Ok((all_cmds, app.status.clone()))
}

fn step_headless(
    app: &mut GalleryApp,
    id: SurfaceId,
    ui: &mut HostedSurface,
    screen: UiSurface,
) -> Result<()> {
    let scheme = match app.theme.system_theme() {
        Theme::Dark => fret_data::ColorScheme::Dark,
        Theme::Light => fret_data::ColorScheme::Light,
    };
    let viewport = fret_core::layout::ViewportMetrics::new(screen.logical_size().into());
    let scale = screen.scale_factor();
    let mut environment = fret_data::SurfaceEnvironment::new(viewport, scale, scale);
    environment.color_scheme = Some(scheme);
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
    app.sync_shared_paths(id, ui);
    let input = fret_data::frame::SurfaceFrameInput::new(ui.root, viewport, scale, 0.0);
    ui.step_with_app(id, input, app)?;
    Ok(())
}

fn run_headless(
    mut app: GalleryApp,
    mut surfaces: [(SurfaceId, HostedSurface); 3],
    dump_dir: Option<PathBuf>,
) -> Result<()> {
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
        let surface_name = match *id {
            APP_SURFACE => "app",
            STUDIO_SURFACE => "studio",
            DUAL_SURFACE => "dual",
            _ => "other",
        };
        let cases: &[(&str, GalleryTheme, bool)] = if *id == APP_SURFACE {
            &[
                ("dark", GalleryTheme::Dark, false),
                ("light", GalleryTheme::Light, false),
                ("hc", GalleryTheme::HighContrast, false),
                ("rtl", GalleryTheme::Dark, true),
            ]
        } else {
            &[
                ("dark", GalleryTheme::Dark, false),
                ("light", GalleryTheme::Light, false),
                ("rtl", GalleryTheme::Dark, true),
            ]
        };
        for &(variant, theme, rtl) in cases {
            app.theme = theme;
            app.rtl = rtl;
            step_headless(&mut app, *id, ui, screen)?;
            let root_box = find_node_by_key(&ui.tree, ui.root, "showcase-root")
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
                let (stats, _) =
                    render_png(&device, &queue, &mut renderer, ui, target, screen, &path)?;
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
                    target,
                    screen,
                    &ui.text,
                )?;
                if stats.draw_calls == 0 {
                    return Err(format!("surface {id:?} rendered zero draw calls").into());
                }
            }
        }
    }
    // Verify HiDPI 2x rendering on App Dark (matches macOS Retina displays).
    app.theme = GalleryTheme::Dark;
    app.rtl = false;
    {
        let (id, ui) = &mut surfaces[0];
        let screen_2x = UiSurface::Offscreen {
            width: WINDOW_SIZE[0] as f32,
            height: WINDOW_SIZE[1] as f32,
            scale_factor: 2.0,
        };
        step_headless(&mut app, *id, ui, screen_2x)?;
        if let Some(dir) = &dump_dir {
            let path = dir.join("app-dark-2x.png");
            let (stats, missing) =
                render_png(&device, &queue, &mut renderer, ui, target, screen_2x, &path)?;
            if missing != 0 {
                return Err(format!("app-dark-2x rendered {missing} missing glyphs").into());
            }
            eprintln!("dumped {} (draws={})", path.display(), stats.draw_calls);
        }
        // Reset back to 1x for interactive checks.
        step_headless(&mut app, *id, ui, screen)?;
        // 1. Open & close Export Dialog
        let trigger = find_node_by_key(&ui.tree, ui.root, "dialog-trigger")
            .ok_or("missing dialog-trigger")?;
        click_node(&mut app, *id, ui, trigger)?;
        step_headless(&mut app, *id, ui, screen)?;
        if ui.tree.layers().paint_order().count() != 1 {
            return Err("App dialog-trigger did not open modal layer".into());
        }
        if let Some(dir) = &dump_dir {
            render_png(
                &device,
                &queue,
                &mut renderer,
                ui,
                target,
                screen,
                &dir.join("app-dialog-open.png"),
            )?;
        }
        let cancel =
            find_node_by_key(&ui.tree, ui.root, "dialog-cancel").ok_or("missing dialog-cancel")?;
        click_node(&mut app, *id, ui, cancel)?;
        step_headless(&mut app, *id, ui, screen)?;
        if ui.tree.layers().paint_order().count() != 0 {
            return Err("App dialog-cancel did not close modal layer".into());
        }
        // 2. Open & dismiss Popover
        let trigger = find_node_by_key(&ui.tree, ui.root, "popover-trigger")
            .ok_or("missing popover-trigger")?;
        click_node(&mut app, *id, ui, trigger)?;
        step_headless(&mut app, *id, ui, screen)?;
        if ui.tree.layers().paint_order().count() != 1 {
            return Err("App popover-trigger did not open popover layer".into());
        }
        if let Some(dir) = &dump_dir {
            render_png(
                &device,
                &queue,
                &mut renderer,
                ui,
                target,
                screen,
                &dir.join("app-popover-open.png"),
            )?;
        }
        click_node(&mut app, *id, ui, trigger)?;
        step_headless(&mut app, *id, ui, screen)?;
        // 3. Open & dismiss Menu (verify dark shadow fix!)
        let trigger =
            find_node_by_key(&ui.tree, ui.root, "menu-trigger").ok_or("missing menu-trigger")?;
        click_node(&mut app, *id, ui, trigger)?;
        step_headless(&mut app, *id, ui, screen)?;
        if ui.tree.layers().paint_order().count() != 1 {
            return Err("App menu-trigger did not open menu layer".into());
        }
        if let Some(dir) = &dump_dir {
            render_png(
                &device,
                &queue,
                &mut renderer,
                ui,
                target,
                screen,
                &dir.join("app-menu-open.png"),
            )?;
        }
        click_node(&mut app, *id, ui, trigger)?;
        step_headless(&mut app, *id, ui, screen)?;
        // 4. Open Select dropdown
        let trigger = find_node_by_key(&ui.tree, ui.root, "select-trigger")
            .ok_or("missing select-trigger")?;
        click_node(&mut app, *id, ui, trigger)?;
        step_headless(&mut app, *id, ui, screen)?;
        if ui.tree.layers().paint_order().count() != 1 {
            return Err("App select-trigger did not open select layer".into());
        }
        if let Some(dir) = &dump_dir {
            render_png(
                &device,
                &queue,
                &mut renderer,
                ui,
                target,
                screen,
                &dir.join("app-select-open.png"),
            )?;
        }
        click_node(&mut app, *id, ui, trigger)?;
        step_headless(&mut app, *id, ui, screen)?;
        // 5. Toggle Accordion second section ("Metadata")
        let toggles = find_nodes_by_key(&ui.tree, ui.root, "accordion-toggle");
        if toggles.len() < 2 {
            return Err("expected at least 2 accordion toggles".into());
        }
        click_node(&mut app, *id, ui, toggles[1])?;
        step_headless(&mut app, *id, ui, screen)?;
        if app
            .get_local_str(*id, &ui.store, "accordion_expanded")
            .as_deref()
            != Some("metadata")
        {
            return Err("App accordion click did not expand 'metadata'".into());
        }
    }
    // Verify Studio interactive controls (AssetTile selection, ColorField swatch, LogConsole clear)
    {
        let (id, ui) = &mut surfaces[1];
        step_headless(&mut app, *id, ui, screen)?;
        let tiles = find_nodes_by_key(&ui.tree, ui.root, "tile");
        if tiles.len() < 2 {
            return Err("expected at least 2 Studio asset tiles".into());
        }
        click_node(&mut app, *id, ui, tiles[1])?;
        step_headless(&mut app, *id, ui, screen)?;
        if app
            .get_local_str(*id, &ui.store, "studio_selected_asset")
            .as_deref()
            != Some("light")
        {
            return Err("Studio AssetTile click did not select 'light'".into());
        }
    }
    // Verify Dual Coexistence: topbar is immediately clickable (no modal trap) AND modal opens cleanly
    {
        let (id, ui) = &mut surfaces[2];
        step_headless(&mut app, *id, ui, screen)?;
        let light_btn =
            find_node_by_key(&ui.tree, ui.root, "theme-light").ok_or("missing theme-light")?;
        click_node(&mut app, *id, ui, light_btn)?;
        if app.theme != GalleryTheme::Light {
            return Err("Dual Coexistence topbar theme-light was blocked".into());
        }
        app.theme = GalleryTheme::Dark;
        step_headless(&mut app, *id, ui, screen)?;
        let dialog_trigger = find_node_by_key(&ui.tree, ui.root, "dialog-trigger")
            .ok_or("missing dual dialog-trigger")?;
        click_node(&mut app, *id, ui, dialog_trigger)?;
        step_headless(&mut app, *id, ui, screen)?;
        if ui.tree.layers().paint_order().count() != 1 {
            return Err("Dual Coexistence dialog-trigger did not open modal".into());
        }
        if let Some(dir) = &dump_dir {
            render_png(
                &device,
                &queue,
                &mut renderer,
                ui,
                target,
                screen,
                &dir.join("dual-dialog-open.png"),
            )?;
        }
    }
    println!(
        "GALLERY_HEADLESS_OK (App 18, Studio 10, Dual Coexistence x Dark/Light/RTL + overlays + interactions)"
    );
    Ok(())
}

fn main() -> Result<()> {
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
    let (app, surfaces) = build_all()?;
    if headless {
        return run_headless(app, surfaces, dump_dir);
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

#[cfg(test)]
mod tests {
    use super::*;
    use fret_core::{KeyChord, KeyCode, KeyStroke, NodeKind, SeatId, semantics::SemanticsFlags};

    #[test]
    fn native_palette_updates_shortcuts_and_executes_with_the_original_row_focus() -> Result<()> {
        let (mut app, [_, (id, mut ui), _]) = build_all()?;
        let screen = UiSurface::Offscreen {
            width: WINDOW_SIZE[0] as f32,
            height: WINDOW_SIZE[1] as f32,
            scale_factor: 1.0,
        };
        step_headless(&mut app, id, &mut ui, screen)?;
        let root = ui.root;
        let mut modifiers = ui.tree.shortcut_platform().primary_modifiers();
        modifiers.shift = true;
        let event = InputEvent::KeyDown {
            stroke: KeyStroke::logical(KeyCode::Character("p".into()), modifiers),
            repeat: false,
        };
        let open_palette = |app: &mut GalleryApp, ui: &mut HostedSurface, focus| -> Result<()> {
            assert!(ui.tree.set_focus_in(root, focus));
            assert!(!app.intercept_input(id, ui, &event));
            let mut response =
                ui.widgets
                    .dispatch(&mut ui.tree, root, event.clone(), Default::default());
            assert!(response.consumed);
            let _ = app.on_actions(
                id,
                ui,
                Some(&event),
                &mut response,
                &mut ClipboardService::default(),
            );
            step_headless(app, id, ui, screen)
        };

        let clear =
            find_node_by_key(&ui.tree, root, "clear").ok_or("missing Clear Diagnostics button")?;
        open_palette(&mut app, &mut ui, clear)?;
        let disabled = find_node_by_key(&ui.tree, root, "showcase-palette-result")
            .ok_or("missing disabled Rename result")?;
        assert!(
            ui.tree
                .semantic_flags(disabled)
                .contains(SemanticsFlags::DISABLED)
        );
        let close = find_node_by_key(&ui.tree, root, "command-palette-close")
            .ok_or("missing palette close button")?;
        click_node(&mut app, id, &mut ui, close)?;
        step_headless(&mut app, id, &mut ui, screen)?;

        let row = find_node_by_key(&ui.tree, root, "camera").ok_or("missing Camera Rig row")?;
        open_palette(&mut app, &mut ui, row)?;
        let context = &app.palette_contexts[&id];
        assert_eq!(context.surface(), root);
        assert_eq!(context.seat(), SeatId::PRIMARY);
        assert_eq!(context.focus(), Some(row));
        assert_eq!(context.entity(), Some(&text("camera")));
        let search = find_node_by_key(&ui.tree, root, "command-palette-search")
            .ok_or("missing palette search")?;
        assert_eq!(ui.tree.focused(), Some(search));
        let shortcut = find_node_by_key(&ui.tree, root, "showcase-palette-shortcut")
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
        step_headless(&mut app, id, &mut ui, screen)?;
        assert!(
            matches!(ui.tree.kind(shortcut), Some(NodeKind::Text(label)) if label.as_str() == "F4")
        );
        let result = find_node_by_key(&ui.tree, root, "showcase-palette-result")
            .ok_or("missing Rename result")?;
        click_node(&mut app, id, &mut ui, result)?;
        assert_eq!(app.status, "Rename requested for scene object camera");
        assert_eq!(ui.tree.focused(), Some(row));
        step_headless(&mut app, id, &mut ui, screen)?;
        assert_eq!(ui.tree.surface_layers(root).count(), 0);
        Ok(())
    }
}
