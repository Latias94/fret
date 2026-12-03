//! Interactive showcase of Fret's official App and Studio `.fret` component registries,
//! plus Dual-Registry same-window coexistence with live Dark/Light/High-Contrast and LTR/RTL switching.
//!
//! Run from the repository root:
//! `cargo run --release -p fret-host --example gallery`
//! Pass `--headless` to verify all three views offscreen without opening a window.
//! Press the platform primary modifier + Shift + P to open the command palette.

use std::{
    collections::{BTreeMap, btree_map::Entry},
    fs,
    num::NonZeroUsize,
    path::{Path, PathBuf},
    sync::Arc,
    time::Duration,
};

use fret_core::{
    ActionId, ChangeSource, CommandAvailability, CommandContext, CommandDescriptor, EditPhase,
    InputEvent, InputResponse, NodeId, PointerButton, PointerId, PseudoState, UiAction, UiTree,
    UiValue,
    behaviors::KeepLifecycle,
    input::PointerPhase,
    semantics::LiveRegion,
    text::{Blob, GenericFamily, TextLayoutCache},
};
use fret_data::{
    BlueprintError, DataStore, UiBlueprint,
    asset::{
        AssetBytes, AssetProvider, AssetUri, CompositeAssetProvider, LoadOutcome,
        MemoryAssetProvider, load_blueprint,
    },
    frame::SurfaceFrameInput,
    patch::{CustomTagSpec, MountOptions, MountedBlueprint},
};
use fret_grid::DATA_GRID_TAG;
use fret_host::{
    dock::{HostWindowId, SurfaceId},
    session::{
        ClipboardService, FrameRequests, HostApp, HostCommand, HostConfig, HostEnvironment,
        HostSession, HostedSurface, RedrawPolicy,
    },
};
use fret_render::{Color, UiSurface};
use fret_table::DATA_TABLE_TAG;
use fret_ui_assets::BuiltinAssetProvider;
use fret_widgets::{
    Toast, ToastId, ToastQueue, UiSurfaceRuntime, WIDGET_TAGS, primitives::Widgets,
};
use winit::window::Theme;

#[path = "gallery/collections.rs"]
mod collections;
#[path = "gallery/settings.rs"]
mod settings;
#[path = "gallery/verification.rs"]
mod verification;

use collections::GalleryCollections;
use settings::SettingsForm;
use verification::{gallery_key, verify_settings, verify_staples};

type Result<T> = std::result::Result<T, Box<dyn std::error::Error>>;
type GallerySurfaces = [(SurfaceId, HostedSurface); 3];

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

const APP_SHELL_FRET: &str = r#"
import "@fret-ui/app/gallery.fret"

theme dark color-scheme=dark {
    import "@fret-ui/app/themes/dark.fret"
}
theme light color-scheme=light {
    import "@fret-ui/app/themes/light.fret"
}
theme high-contrast high-contrast=#true {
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
    height 48
    flex-shrink 0
    align-items center
    gap $space.md
    padding-start $space.lg
    padding-end $space.lg
    bg $surface.raised
    border-bottom-width 1
    border-color $border.subtle
}
style ".showcase-group" { align-items center; gap 6; }
style ".showcase-sep" { width 1; height 18; bg $border.subtle; margin-start 2; margin-end 2; }
style ".showcase-pill" {
    height 28
    padding-start $space.md
    padding-end $space.md
    align-items center
    justify-content center
    vertical-align center
    radius $radius.sm
    bg $surface.elevated
    border-width 1
    border-color $border.subtle
    color $text.primary
    font-family $font.ui
    font-size $font.size-sm
    font-weight 500
    cursor pointer
    transition bg "80ms" ease-out
    transition border-color "80ms" ease-out
}
style ".showcase-pill:hover" { border-color $border.strong; bg $accent.subtle; }
style ".showcase-pill.active" { bg $accent.primary; border-color $accent.primary; color $text.on-accent; }
style ".showcase-pill:active" {
    bg $surface.raised
    border-color $border.strong
    transition bg "0ms" linear
    transition border-color "0ms" linear
}
style ".showcase-pill.active:active" { bg $accent.active; border-color $accent.active; }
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
                button id=nav-app class=showcase-pill class:active=#true label="App" on-click="showcase.view" arg="app"
                button id=nav-studio class=showcase-pill label="Studio" on-click="showcase.view" arg="studio"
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
            use "Gallery" id=gallery hosted_collections=#true selected_render_quality="{gallery.render_quality}"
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
    height 48
    flex-shrink 0
    align-items center
    gap $space.lg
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
    vertical-align center
    radius $radius.sm
    bg $surface.elevated
    border-width 1
    border-color $border.subtle
    color $text.primary
    font-family $font.ui
    font-size $font.size-sm
    font-weight 500
    cursor pointer
    transition bg "80ms" ease-out
    transition border-color "80ms" ease-out
}
style ".showcase-pill:hover" { border-color $border.strong; bg $surface.hover; }
style ".showcase-pill.active" { bg $accent.primary; border-color $accent.primary; color $text.on-accent; }
style ".showcase-pill:active" {
    bg $surface.pressed
    border-color $border.strong
    transition bg "0ms" linear
    transition border-color "0ms" linear
}
style ".showcase-pill.active:active" { bg $accent.active; border-color $accent.active; }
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
                button id=nav-app class=showcase-pill label="App" on-click="showcase.view" arg="app"
                button id=nav-studio class=showcase-pill class:active=#true label="Studio" on-click="showcase.view" arg="studio"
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
state settings_dirty #false
state settings_stale #false
state settings_error ""
state draft_name ""
state draft_samples ""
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
    height 48
    flex-shrink 0
    align-items center
    gap $studio::space.lg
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
    vertical-align center
    radius $studio::radius.sm
    bg $studio::surface.elevated
    border-width 1
    border-color $studio::border.subtle
    color $studio::text.primary
    font-family $studio::font.ui
    font-size $studio::font.size-sm
    font-weight 500
    cursor pointer
    transition bg "80ms" ease-out
    transition border-color "80ms" ease-out
}
style ".showcase-pill:hover" { border-color $studio::border.strong; bg $studio::surface.hover; }
style ".showcase-pill.active" { bg $studio::accent.primary; border-color $studio::accent.primary; color $studio::text.on-accent; }
style ".showcase-pill:active" {
    bg $studio::surface.pressed
    border-color $studio::border.strong
    transition bg "0ms" linear
    transition border-color "0ms" linear
}
style ".showcase-pill.active:active" { bg $studio::accent.active; border-color $studio::accent.active; }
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
style ".showcase-settings-body" { flex-direction column; gap $app::space.md; }
style ".showcase-settings-summary" { color $app::text.primary; font-family $app::font.ui; font-size $app::font.size-md; font-variant-numeric tabular; }
style ".showcase-settings-warning" { color $app::status.warning; font-family $app::font.ui; font-size $app::font.size-md; }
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
                button id=nav-app class=showcase-pill label="App" on-click="showcase.view" arg="app"
                button id=nav-studio class=showcase-pill label="Studio" on-click="showcase.view" arg="studio"
                button id=nav-dual class=showcase-pill class:active=#true label="Dual Coexistence" on-click="showcase.view" arg="dual"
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
        box id=dual-stage class=showcase-dual-stage {
            box id=dual-app-pane class=showcase-dual-app-pane {
                text class=showcase-dual-kicker value="@fret-ui/app (36px density)"
                use "app::Card" id=dual-app-card title="Project settings" description="App tokens and 36px controls live beside Studio (28px) in the same window." {
                    slot default {
                        use "app::Badge" id=dual-badge label="Ready" tone="success"
                        text id=committed-name class=showcase-settings-summary value="Project: {showcase.settings['name']}"
                        text id=committed-samples class=showcase-settings-summary value="Samples: {showcase.settings['samples']}"
                        use "app::Switch" id=dual-sync label="Live preview sync" checked="{live_sync}"
                        use "app::Dialog" id=settings open="{settings_open}" title="Project settings" trigger_label="Edit project settings" confirm_label="Save" on_open="preview.settings.open" on_close="preview.settings.close" on_confirm="preview.settings.save" {
                            slot body id=settings-form {
                                box id=settings-fields class=showcase-settings-body {
                                    if "{settings_stale}" id=has-conflict {
                                        text id=settings-conflict role=alert aria-live=assertive class=showcase-settings-warning value="Project settings changed elsewhere. Reload to edit the current values."
                                        use "app::Button" id=settings-reload label="Reload settings" variant="outline" action="preview.settings.reload" test-id=settings-reload
                                    }
                                    use "app::Input" id=settings-name label="Project name" value="{draft_name}" autofocus=#true
                                    use "app::Input" id=settings-samples label="Samples" description="Range: 1–64 samples." error="{settings_error}" value="{draft_samples}" numeric=#true
                                    if "{settings_dirty}" id=has-draft-edits {
                                        text id=settings-dirty role=status class=showcase-settings-summary value="Unsaved changes"
                                    }
                                }
                            }
                        }
                        use "app::Button" id=settings-undo label="Undo settings change" variant="ghost" disabled="{!showcase.settings_can_undo}" action="preview.settings.undo" test-id=settings-undo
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
    SettingsForm::seed(&mut store);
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
        "gallery.commands",
        [(EXPORT_PNG, "Export PNG"), (EXPORT_JPEG, "Export JPEG")]
            .map(|(id, label)| record([("id", text(id)), ("label", text(label))])),
    );
    set_list(
        &mut store,
        "gallery.export_columns",
        [("name", "File"), ("status", "Status")]
            .map(|(id, label)| record([("id", text(id)), ("label", text(label))])),
    );
    let quality = [
        ("Draft", false),
        ("Balanced", false),
        ("High", false),
        ("Ultra", true),
    ];
    set_list(
        &mut store,
        "gallery.quality_options",
        quality.map(|(label, disabled)| {
            record([
                ("id", text(label)),
                ("label", text(label)),
                ("disabled", disabled.into()),
            ])
        }),
    );
    set_str(&mut store, "gallery.render_quality", "Balanced");
    set_list(
        &mut store,
        "gallery.menu_items",
        [
            record([
                ("id", text("duplicate")),
                ("label", text("Duplicate")),
                ("shortcut", text("D")),
            ]),
            record([("id", text("divider")), ("separator", true.into())]),
            record([
                ("id", text("grid")),
                ("label", text("Include grid")),
                ("checked", false.into()),
            ]),
            record([
                ("id", text("export")),
                ("label", text("Export")),
                (
                    "items",
                    UiValue::List(
                        [
                            record([("id", text("png")), ("label", text("PNG"))]),
                            record([("id", text("jpeg")), ("label", text("JPEG"))]),
                        ]
                        .into(),
                    ),
                ),
            ]),
            record([
                ("id", text("archive")),
                ("label", text("Archive")),
                ("disabled", true.into()),
            ]),
        ],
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

fn palette_panel(ui: &HostedSurface) -> Option<fret_core::NodeId> {
    ui.tree
        .surface_layers(ui.root)
        .rfind(|layer| ui.tree.key(layer.root) == Some("command-palette-panel"))
        .map(|layer| layer.root)
}

fn mount_showcase(
    id: SurfaceId,
    blueprint: UiBlueprint,
    tags: &[CustomTagSpec],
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
    let ui = HostedSurface::new(tree, store, Widgets::default(), mount.root());
    Ok((ui, mount))
}

fn showcase_fonts(headless: bool) -> TextLayoutCache {
    let mut text = TextLayoutCache::new();
    #[cfg(all(feature = "system-fonts", not(target_arch = "wasm32")))]
    if !headless {
        text = TextLayoutCache::with_system_fonts();
    }
    text.register_font_blob(Blob::new(Arc::new(ttf_noto_sans::REGULAR)));
    if headless {
        let fonts = text.font_collection_mut();
        let mono: &[u8] =
            include_bytes!("../../../kits/fret-test/tests/fixtures/FiraMono-subset.ttf");
        let registered = fonts.register_fonts(Blob::new(Arc::new(mono)), None);
        for generic in [GenericFamily::UiMonospace, GenericFamily::Monospace] {
            let fallback: Vec<_> = fonts.generic_families(generic).collect();
            fonts.set_generic_families(
                generic,
                registered.iter().map(|(id, _)| *id).chain(fallback),
            );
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
    swatch_index: usize,
    log_cleared: bool,
    collections: GalleryCollections,
    settings: SettingsForm,
    toasts: ToastQueue,
    toast_panel: Option<NodeId>,
}

impl GalleryApp {
    fn sync_shared_paths(&mut self, id: SurfaceId, ui: &mut HostedSurface) {
        set_str(&mut ui.store, "showcase.theme", self.theme.name());
        set_str(&mut ui.store, "showcase.status", &self.status);
        if id == APP_SURFACE {
            let visible = self.toasts.visible().next();
            let open = ui.store.path("showcase.toast_open");
            let _ = ui.store.set(open, visible.is_some().into());
            let payload = ui.store.path("showcase.toast_id");
            let _ = ui.store.set(
                payload,
                visible.map_or(UiValue::Null, |(id, _)| UiValue::Str(id.to_string().into())),
            );
            if let Some((_, toast)) = visible {
                set_str(&mut ui.store, "showcase.toast_message", &toast.message);
                set_str(
                    &mut ui.store,
                    "showcase.toast_tone",
                    if toast.live == LiveRegion::Assertive {
                        "danger"
                    } else {
                        "success"
                    },
                );
            }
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

    fn tick_toasts(&mut self, ui: &HostedSurface, dt: f32) -> bool {
        let visible = self.toasts.visible().next().map(|(id, _)| id);
        let Some(toast) = visible else {
            return false;
        };
        if self
            .toast_panel
            .is_none_or(|node| ui.tree.kind(node).is_none())
        {
            self.toast_panel = find_node_by_key(&ui.tree, ui.root, "toast-panel");
        }
        let hovered = self
            .toast_panel
            .is_some_and(|id| ui.tree.pseudo_state(id).contains(PseudoState::HOVERED));
        let _ = self.toasts.set_hovered(toast, hovered);
        let _ = self.toasts.tick(Duration::from_secs_f32(dt));
        self.toasts
            .visible()
            .any(|(_, toast)| toast.timeout.is_some())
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
        match id {
            APP_SURFACE => self.collections.flush(runtime, mount),
            DUAL_SURFACE => {
                self.settings.refresh(runtime.frame.store, mount);
                runtime.flush([mount])
            }
            _ => runtime.flush([mount]),
        }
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
        if id == APP_SURFACE {
            self.collections.frame(input);
            if self.tick_toasts(ui, input.delta_seconds) {
                requests.redraw = RedrawPolicy::Continuous;
            }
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
            && let Some(row) = ui.tree.focused_for_seat(event.seat())
            && ui.widgets.tree_row_parts(row).is_some()
        {
            let entity = ui.tree.key(row).map(text);
            ui.tree.set_command_entity(row, entity);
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
        _text: &mut TextLayoutCache,
    ) -> Vec<HostCommand> {
        let mut commands = Vec::new();
        if id == APP_SURFACE
            && let Some(event) = event
        {
            self.collections
                .input_after(&mut ui.tree, ui.root, event, response);
        }
        let mut actions = ui.store.drain_actions(&mut ui.tree).into_iter();
        while let Some(action) = actions.next().or_else(|| {
            actions = ui.store.drain_actions(&mut ui.tree).into_iter();
            actions.next()
        }) {
            if let UiAction::SetPath {
                path,
                mode,
                phase: EditPhase::Commit,
                channel: None,
                ..
            } = &action
                && matches!(
                    ui.store.resolve_path(*path),
                    Some(
                        "gallery.outliner_selection"
                            | "gallery.outliner_expanded"
                            | "gallery.render_quality"
                    )
                )
            {
                if let Some(value) = ui
                    .store
                    .get(*path)
                    .and_then(|baseline| mode.apply_to(baseline))
                {
                    let _ = ui.store.set(*path, value);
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
                    self.toasts.push(Toast {
                        message: "Export prepared.".into(),
                        timeout: Some(Duration::from_secs(5)),
                        live: LiveRegion::Polite,
                    });
                    self.toast_panel = None;
                    self.status = "Export confirmed".into();
                }
                "gallery.toast.dismiss" => {
                    if let Ok(toast) = arg.parse::<ToastId>()
                        && self.toasts.dismiss(toast)
                    {
                        self.toast_panel = None;
                    }
                }
                "gallery.password.submit" => {
                    let submitted = ui
                        .tree
                        .parent(source)
                        .and_then(|frame| find_node_by_key(&ui.tree, frame, "password-input"))
                        .and_then(|input| ui.tree.text_edit(input))
                        .is_some_and(|editor| !editor.draft().is_empty());
                    self.status = if submitted {
                        "Password submitted"
                    } else {
                        "Enter a preview password"
                    }
                    .into();
                }
                "gallery.confirm.open" => {
                    self.set_local(id, &mut ui.store, "confirm_open", true.into());
                }
                "gallery.confirm.cancel" | "gallery.confirm.apply" => {
                    let confirmed = name == "gallery.confirm.apply";
                    self.set_local(id, &mut ui.store, "confirm_open", false.into());
                    if confirmed {
                        self.set_local(id, &mut ui.store, "workspace_notes", text(""));
                        self.status = "Review notes cleared".into();
                    }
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
                        && let Some(panel) = ui.tree.find_by_key(ui.root, "command-palette-panel")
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
                    if let Some(action) = payload
                        .as_ref()
                        .and_then(UiValue::as_i64)
                        .and_then(|id| u32::try_from(id).ok())
                        .map(ActionId)
                        && let Some(opening) = command_context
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
        }
        self.sync_shared_paths(id, ui);
        commands
    }

    fn on_error(&mut self, _window: HostWindowId, error: &str) {
        eprintln!("Fret gallery error: {error}");
    }
}

fn build_all() -> Result<(GalleryApp, GallerySurfaces)> {
    let mut shells = MemoryAssetProvider::default();
    for (uri, source) in [
        ("app_showcase.fret", APP_SHELL_FRET),
        ("studio_showcase.fret", STUDIO_SHELL_FRET),
        ("dual_showcase.fret", DUAL_SHELL_FRET),
    ] {
        shells.insert(uri, AssetBytes::Static(source.as_bytes()))?;
    }
    let mut assets = CompositeAssetProvider::new(shells, BuiltinAssetProvider::new())?;
    let tags = custom_tags();
    let (app_ui, app_mount) = mount_showcase(
        APP_SURFACE,
        blueprint(&mut assets, "app_showcase.fret")?,
        &tags,
    )?;
    let (studio_ui, studio_mount) = mount_showcase(
        STUDIO_SURFACE,
        blueprint(&mut assets, "studio_showcase.fret")?,
        &tags,
    )?;
    let (dual_ui, dual_mount) = mount_showcase(
        DUAL_SURFACE,
        blueprint(&mut assets, "dual_showcase.fret")?,
        &tags,
    )?;

    let mut mounts = BTreeMap::new();
    mounts.insert(APP_SURFACE, app_mount);
    mounts.insert(STUDIO_SURFACE, studio_mount);
    mounts.insert(DUAL_SURFACE, dual_mount);
    let mut toasts = ToastQueue::new(NonZeroUsize::MIN);
    toasts.push(Toast {
        message: "Atlas was saved locally.".into(),
        timeout: None,
        live: LiveRegion::Polite,
    });
    let app = GalleryApp {
        mounts,
        palette_contexts: BTreeMap::new(),
        theme: GalleryTheme::Dark,
        rtl: false,
        status: "Interactive showcase - click any control or switch view/theme/RTL".into(),
        swatch_index: 0,
        log_cleared: false,
        collections: GalleryCollections::default(),
        settings: SettingsForm::default(),
        toasts,
        toast_panel: None,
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

struct HeadlessGallery {
    app: GalleryApp,
    text_cache: TextLayoutCache,
}

impl HeadlessGallery {
    fn new() -> Result<(Self, GallerySurfaces)> {
        let (app, surfaces) = build_all()?;
        let text_cache = showcase_fonts(true);
        Ok((Self { app, text_cache }, surfaces))
    }

    fn actions(
        &mut self,
        id: SurfaceId,
        ui: &mut HostedSurface,
        event: Option<&InputEvent>,
        response: &mut InputResponse,
    ) -> Vec<HostCommand> {
        self.app.on_actions(
            id,
            ui,
            event,
            response,
            &mut ClipboardService::default(),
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
    let mut response =
        ui.widgets
            .dispatch(&mut ui.tree, ui.root, event.clone(), Default::default());
    let attempts: Vec<_> = ui.tree.drain_dismiss_attempts().collect();
    for attempt in attempts {
        let accept = gallery.app.accept_dismiss_attempt(id, ui, attempt);
        let _ = ui.tree.resolve_dismiss_attempt(attempt, accept);
    }
    let commands = gallery.actions(id, ui, Some(&event), &mut response);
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

fn step_headless(
    gallery: &mut HeadlessGallery,
    id: SurfaceId,
    ui: &mut HostedSurface,
    screen: UiSurface,
) -> Result<()> {
    let HeadlessGallery { app, text_cache } = gallery;
    let scheme = match app.theme.system_theme() {
        Theme::Dark => fret_data::ColorScheme::Dark,
        Theme::Light => fret_data::ColorScheme::Light,
    };
    let mut input = headless_frame_input(ui.root, screen);
    let scale = screen.scale_factor();
    let mut environment = fret_data::SurfaceEnvironment::new(input.viewport, scale, scale);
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
    if id == APP_SURFACE {
        app.collections.frame(input);
    }
    app.sync_shared_paths(id, ui);
    ui.step_with_app(id, input, text_cache, app)?;
    // Entrance timelines start after overlay placement during the first layout.
    input.delta_seconds = 0.16;
    ui.step_with_app(id, input, text_cache, app)?;
    Ok(())
}

fn run_headless(dump_dir: Option<PathBuf>) -> Result<()> {
    let (mut gallery, mut surfaces) = HeadlessGallery::new()?;
    let instance = wgpu::Instance::default();
    let adapter = pollster::block_on(instance.request_adapter(&Default::default()))?;
    let (device, queue) = pollster::block_on(adapter.request_device(&Default::default()))?;
    let mut renderer = fret_wgpu::WgpuUiRenderer::new(&device, &adapter)?;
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
        let cases = [
            ("dark", GalleryTheme::Dark, false),
            ("light", GalleryTheme::Light, false),
            ("hc", GalleryTheme::HighContrast, false),
            ("rtl", GalleryTheme::Dark, true),
        ];
        for (variant, theme, rtl) in cases {
            gallery.app.theme = theme;
            gallery.app.rtl = rtl;
            step_headless(&mut gallery, *id, ui, screen)?;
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
        step_headless(&mut gallery, *id, ui, screen_2x)?;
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
        step_headless(&mut gallery, *id, ui, screen)?;
        // 1. Open & close Export Dialog
        let trigger = find_node_by_key(&ui.tree, ui.root, "dialog-trigger")
            .ok_or("missing dialog-trigger")?;
        click_node(&mut gallery, *id, ui, trigger, screen)?;
        step_headless(&mut gallery, *id, ui, screen)?;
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
            find_node_by_key(&ui.tree, ui.root, "dialog-cancel").ok_or("missing dialog-cancel")?;
        click_node(&mut gallery, *id, ui, cancel, screen)?;
        step_headless(&mut gallery, *id, ui, screen)?;
        if ui.tree.layers().paint_order().count() != 0 {
            return Err("App dialog-cancel did not close modal layer".into());
        }
        // 2. Open & dismiss Popover
        let trigger = find_node_by_key(&ui.tree, ui.root, "popover-trigger")
            .ok_or("missing popover-trigger")?;
        click_node(&mut gallery, *id, ui, trigger, screen)?;
        step_headless(&mut gallery, *id, ui, screen)?;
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
        click_node(&mut gallery, *id, ui, trigger, screen)?;
        step_headless(&mut gallery, *id, ui, screen)?;
        // 3. Open & dismiss Menu (verify dark shadow fix!)
        let trigger =
            find_node_by_key(&ui.tree, ui.root, "menu-trigger").ok_or("missing menu-trigger")?;
        click_node(&mut gallery, *id, ui, trigger, screen)?;
        step_headless(&mut gallery, *id, ui, screen)?;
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
        click_node(&mut gallery, *id, ui, trigger, screen)?;
        step_headless(&mut gallery, *id, ui, screen)?;
        // 4. Open Select dropdown
        let trigger = find_node_by_key(&ui.tree, ui.root, "select-trigger")
            .ok_or("missing select-trigger")?;
        click_node(&mut gallery, *id, ui, trigger, screen)?;
        step_headless(&mut gallery, *id, ui, screen)?;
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
        dispatch_gallery_event(
            &mut gallery,
            *id,
            ui,
            gallery_key(fret_core::KeyCode::Escape),
        );
        step_headless(&mut gallery, *id, ui, screen)?;
        // 5. Toggle Accordion second section ("Metadata")
        let toggles = find_nodes_by_key(&ui.tree, ui.root, "accordion-toggle");
        if toggles.len() < 2 {
            return Err("expected at least 2 accordion toggles".into());
        }
        click_node(&mut gallery, *id, ui, toggles[1], screen)?;
        step_headless(&mut gallery, *id, ui, screen)?;
        if gallery
            .app
            .get_local_str(*id, &ui.store, "accordion_expanded")
            .as_deref()
            != Some("metadata")
        {
            return Err("App accordion click did not expand 'metadata'".into());
        }
        if let Some(dir) = &dump_dir
            && let Some(scroll) = find_node_by_key(&ui.tree, ui.root, "showcase-scroll")
        {
            for (name, theme) in [
                ("app-dark-scrolled.png", GalleryTheme::Dark),
                ("app-light-scrolled.png", GalleryTheme::Light),
            ] {
                gallery.app.theme = theme;
                let _ = ui.tree.set_scroll_offset(scroll, [0.0, 620.0]);
                step_headless(&mut gallery, *id, ui, screen)?;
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
            step_headless(&mut gallery, *id, ui, screen)?;
        }
        verify_staples(&mut gallery, ui, screen)?;
    }
    // Verify Studio interactive controls (AssetTile selection, ColorField swatch, LogConsole clear)
    {
        let (id, ui) = &mut surfaces[1];
        step_headless(&mut gallery, *id, ui, screen)?;
        let tiles = find_nodes_by_key(&ui.tree, ui.root, "tile");
        if tiles.len() < 2 {
            return Err("expected at least 2 Studio asset tiles".into());
        }
        click_node(&mut gallery, *id, ui, tiles[1], screen)?;
        step_headless(&mut gallery, *id, ui, screen)?;
        if gallery
            .app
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
        step_headless(&mut gallery, *id, ui, screen)?;
        let light_btn =
            find_node_by_key(&ui.tree, ui.root, "theme-light").ok_or("missing theme-light")?;
        click_node(&mut gallery, *id, ui, light_btn, screen)?;
        if gallery.app.theme != GalleryTheme::Light {
            return Err("Dual Coexistence topbar theme-light was blocked".into());
        }
        gallery.app.theme = GalleryTheme::Dark;
        step_headless(&mut gallery, *id, ui, screen)?;
        let dialog_trigger = find_node_by_key(&ui.tree, ui.root, "dialog-trigger")
            .ok_or("missing dual dialog-trigger")?;
        click_node(&mut gallery, *id, ui, dialog_trigger, screen)?;
        step_headless(&mut gallery, *id, ui, screen)?;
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
        verify_settings(&mut gallery, ui, screen)?;
    }
    println!(
        "GALLERY_HEADLESS_OK (App, Studio, Dual across Dark/Light/High Contrast/RTL; overlays, staples, and Settings)"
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
    if headless {
        return run_headless(dump_dir);
    }
    let (app, surfaces) = build_all()?;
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
    host.run(app)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use fret_core::{
        KeyChord, KeyCode, KeyStroke, NodeKind, SeatId, observe::SnapshotMode,
        semantics::SemanticsFlags,
    };

    const SCREEN: UiSurface = UiSurface::Offscreen {
        width: WINDOW_SIZE[0] as f32,
        height: WINDOW_SIZE[1] as f32,
        scale_factor: 1.0,
    };

    #[test]
    fn headless_font_generics_are_fixed_to_bundled_faces() {
        let mut text = showcase_fonts(true);
        let fonts = text.font_collection_mut();
        let sans = fonts.family_id("Noto Sans").unwrap();
        let mono = fonts.family_id("Fira Mono").unwrap();
        for generic in [GenericFamily::SystemUi, GenericFamily::SansSerif] {
            assert!(fonts.generic_families(generic).eq([sans]));
        }
        for generic in [GenericFamily::UiMonospace, GenericFamily::Monospace] {
            assert!(fonts.generic_families(generic).eq([mono, sans]));
        }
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
                template Showcase {
                    box id=stage {
                        button id=theme-light position=absolute inset-left="{test.button_x}" inset-top=10 \
                            width=48 height=28 label="Light" on-click="showcase.theme" arg="light"
                    }
                }
                "#,
            )?,
            &[],
        )?;
        gallery.app.mounts.insert(id, mount);
        let x = ui.store.path("test.button_x");
        assert!(ui.store.set(x, 10_i64.into()));
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        let button = verification::required(&ui, "theme-light")?;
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
    fn app_staples_and_pooled_collections_use_the_gallery_paths() -> Result<()> {
        use fret_core::semantics::SemanticsRole;

        let (mut gallery, [(id, mut ui), _, _]) = HeadlessGallery::new()?;
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        let table = verification::required(&ui, "data-table")?;
        let headers = verification::required(&ui, "data-table-columns")?;
        let viewport = verification::required(&ui, "data-table-viewport")?;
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
        let grid = verification::required(&ui, "data-grid-viewport")?;
        let tile = verification::required(&ui, "hero-preview")?;
        assert_eq!(ui.tree.parent(tile), Some(grid));
        assert_eq!(
            ui.tree.semantic_node(tile).map(|node| node.role),
            Some(SemanticsRole::Option)
        );
        click_node(&mut gallery, id, &mut ui, tile, SCREEN)?;
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        assert!(ui.tree.pseudo_state(tile).contains(PseudoState::SELECTED));
        let toast = verification::required(&ui, "toast-dismiss")?;
        click_node(&mut gallery, id, &mut ui, toast, SCREEN)?;
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        assert_eq!(gallery.app.toasts.visible().count(), 0);
        verify_staples(&mut gallery, &mut ui, SCREEN)
    }

    #[test]
    fn delayed_toast_dismiss_keeps_the_promoted_notification() -> Result<()> {
        let (mut gallery, [(id, mut ui), _, _]) = HeadlessGallery::new()?;
        gallery.app.toasts = ToastQueue::new(NonZeroUsize::MIN);
        let first = gallery.app.toasts.push(Toast {
            message: "First notification".into(),
            timeout: Some(Duration::from_secs(1)),
            live: LiveRegion::Polite,
        });
        let second = gallery.app.toasts.push(Toast {
            message: "Second notification".into(),
            timeout: None,
            live: LiveRegion::Polite,
        });
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        let dismiss = verification::required(&ui, "toast-dismiss")?;
        assert!(ui.tree.activate_semantic(ui.root, dismiss));
        let [delayed]: [UiAction; 1] = ui
            .store
            .drain_actions(&mut ui.tree)
            .try_into()
            .map_err(|_| "expected one Toast dismiss action")?;
        assert!(
            matches!(&delayed, UiAction::Trigger { payload: Some(value), .. }
                if value.as_str().and_then(|id| id.parse().ok()) == Some(first))
        );
        assert!(gallery.app.toasts.tick(Duration::from_secs(1)));
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        ui.tree.emit_action(delayed);
        gallery.actions(id, &mut ui, None, &mut Default::default());
        assert_eq!(
            gallery.app.toasts.visible().next().map(|(id, _)| id),
            Some(second)
        );
        let payload = ui.store.find_path("showcase.toast_id").unwrap();
        assert_eq!(
            ui.store
                .get(payload)
                .and_then(UiValue::as_str)
                .and_then(|id| id.parse().ok()),
            Some(second)
        );
        let message = ui.store.find_path("showcase.toast_message").unwrap();
        assert_eq!(
            ui.store.get(message).and_then(UiValue::as_str),
            Some("Second notification")
        );
        let dismiss = verification::required(&ui, "toast-dismiss")?;
        click_node(&mut gallery, id, &mut ui, dismiss, SCREEN)?;
        assert_eq!(gallery.app.toasts.visible().len(), 0);
        Ok(())
    }

    #[test]
    fn studio_outliner_commits_host_selection() -> Result<()> {
        let (mut gallery, [_, (id, mut ui), _]) = HeadlessGallery::new()?;
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        let row = verification::required(&ui, "key")?;
        click_node(&mut gallery, id, &mut ui, row, SCREEN)?;
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        let path = ui.store.find_path("gallery.outliner_selection").unwrap();
        assert_eq!(
            ui.store.get(path).and_then(UiValue::as_list),
            Some([text("key")].as_slice())
        );
        assert!(ui.tree.pseudo_state(row).contains(PseudoState::SELECTED));
        Ok(())
    }

    #[test]
    fn gallery_menu_uses_native_check_submenu_and_tooltip_dwell() -> Result<()> {
        use fret_core::behaviors::LayerKind;

        let (mut gallery, [(id, mut ui), _, _]) = HeadlessGallery::new()?;
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        let tip = verification::required(&ui, "tooltip-trigger")?;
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

        let trigger = verification::required(&ui, "menu-trigger")?;
        click_node(&mut gallery, id, &mut ui, trigger, SCREEN)?;
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        let separator = verification::required(&ui, "menu-separator")?;
        assert_eq!(
            ui.tree.semantic_node(separator).map(|node| node.role),
            Some(fret_core::semantics::SemanticsRole::Separator)
        );
        let check = verification::required(&ui, "menu-check")?;
        click_node(&mut gallery, id, &mut ui, check, SCREEN)?;
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        assert!(
            ui.tree
                .semantic_flags(check)
                .contains(SemanticsFlags::CHECKED)
        );
        assert_eq!(
            gallery
                .app
                .get_local_str(id, &ui.store, "menu_selection")
                .as_deref(),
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
        let submenu = verification::required(&ui, "menu-submenu")?;
        click_node(&mut gallery, id, &mut ui, submenu, SCREEN)?;
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        let child = verification::required(&ui, "menu-submenu-panel")?;
        assert_eq!(ui.tree.layer_surface(child), Some(ui.root));
        let choice =
            find_node_by_key(&ui.tree, child, "menu-option").ok_or("missing submenu option")?;
        click_node(&mut gallery, id, &mut ui, choice, SCREEN)?;
        step_headless(&mut gallery, id, &mut ui, SCREEN)?;
        assert_eq!(
            gallery
                .app
                .get_local_str(id, &ui.store, "menu_selection")
                .as_deref(),
            Some("png")
        );
        Ok(())
    }

    #[test]
    fn packaged_password_input_keeps_plaintext_out_of_actions_inspector_accesskit_and_clipboard()
    -> Result<()> {
        use accesskit::{NodeId as AccessId, Role, TreeId};
        use fret_a11y::{Accessibility, GraftTarget};

        const SENTINEL: &str = "ExampleDraftOnly9";
        let mut shell = MemoryAssetProvider::default();
        shell.insert(
            "password.fret",
            AssetBytes::Static(
                br#"
            import "@fret-ui/app/index.fret"
            import "@fret-ui/app/themes/light.fret"
            template Showcase {
                use PasswordInput label="Preview password" error="Password is required" on_submit="audit.submit"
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
        let input = verification::required(&ui, "password-input")?;
        let submit = verification::required(&ui, "password-submit")?;
        assert!(ui.tree.set_focus_in(ui.root, input));
        let response = ui.widgets.dispatch(
            &mut ui.tree,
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
        let editor = published(AccessId(ui.tree.semantics_id(input))).unwrap();
        assert_eq!(editor.role(), Role::PasswordInput);
        assert!(
            editor.children().is_empty()
                && editor.value().is_none()
                && editor.text_selection().is_none()
        );
        let label = verification::required(&ui, "field-label")?;
        let error = verification::required(&ui, "field-hint")?;
        let label = AccessId(ui.tree.semantics_id(label));
        let error = AccessId(ui.tree.semantics_id(error));
        assert_eq!(editor.labelled_by(), &[label]);
        assert_eq!(editor.described_by(), &[error]);
        let label = published(label).ok_or("missing public password label")?;
        let error = published(error).ok_or("missing public password error")?;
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
        let response = ui.widgets.dispatch(
            &mut ui.tree,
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
                let mut response =
                    ui.widgets
                        .dispatch(&mut ui.tree, root, event.clone(), Default::default());
                assert!(response.consumed);
                let _ = gallery.actions(id, ui, Some(&event), &mut response);
                step_headless(gallery, id, ui, screen)
            };

        let clear =
            find_node_by_key(&ui.tree, root, "clear").ok_or("missing Clear Diagnostics button")?;
        open_palette(&mut gallery, &mut ui, clear)?;
        let disabled = find_node_by_key(&ui.tree, root, "showcase-palette-result")
            .ok_or("missing disabled Rename result")?;
        assert!(
            ui.tree
                .semantic_flags(disabled)
                .contains(SemanticsFlags::DISABLED)
        );
        let close = find_node_by_key(&ui.tree, root, "command-palette-close")
            .ok_or("missing palette close button")?;
        click_node(&mut gallery, id, &mut ui, close, screen)?;
        step_headless(&mut gallery, id, &mut ui, screen)?;

        let row = find_node_by_key(&ui.tree, root, "camera").ok_or("missing Camera Rig row")?;
        open_palette(&mut gallery, &mut ui, row)?;
        let context = &gallery.app.palette_contexts[&id];
        assert_eq!(context.surface(), root);
        assert_eq!(context.seat(), SeatId::PRIMARY);
        assert_eq!(context.focus(), Some(row));
        assert_eq!(context.entity(), Some(&text("camera")));
        let search = find_node_by_key(&ui.tree, root, "command-palette-search")
            .ok_or("missing palette search")?;
        assert_eq!(ui.tree.focused(), Some(search));
        let panel = verification::required(&ui, "command-palette-panel")?;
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
        assert!(find_node_by_key(&ui.tree, root, "showcase-palette-result").is_none());
        assert!(ui.tree.set_text_selection_utf16(search, [0, 6]));
        dispatch_gallery_event(
            &mut gallery,
            id,
            &mut ui,
            InputEvent::TextCommit(" REN ".into()),
        );
        step_headless(&mut gallery, id, &mut ui, screen)?;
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
        step_headless(&mut gallery, id, &mut ui, screen)?;
        assert!(
            matches!(ui.tree.kind(shortcut), Some(NodeKind::Text(label)) if label.as_str() == "F4")
        );
        let result = find_node_by_key(&ui.tree, root, "showcase-palette-result")
            .ok_or("missing Rename result")?;
        click_node(&mut gallery, id, &mut ui, result, screen)?;
        assert_eq!(
            gallery.app.status,
            "Rename requested for scene object camera"
        );
        assert_eq!(ui.tree.focused(), Some(row));
        step_headless(&mut gallery, id, &mut ui, screen)?;
        assert_eq!(ui.tree.surface_layers(root).count(), 0);
        Ok(())
    }
}
