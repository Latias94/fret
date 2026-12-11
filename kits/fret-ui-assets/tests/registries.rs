use std::{
    collections::{BTreeMap, BTreeSet},
    path::PathBuf,
    sync::Arc,
    time::Duration,
};

use fret_core::{
    ChangeReason, ChangeSource, CueId, CueTrigger, EditMode, EditPhase, HapticKind, InputEvent,
    KeyCode, KeyStroke, NodeId, PseudoState, SeatId, UiAction, UiTree,
    behaviors::LayerKind,
    input::{PointerButton, PointerId, PointerPhase},
    layout::Direction,
    semantics::SemanticsRole,
    text::{Blob, GenericFamily},
};
use fret_data::{
    BlueprintDraft, DataStore, MountId, PathOrigin, PathPrivacy, SandboxPolicy, UiBlueprint,
    UiValue,
    asset::{AssetBytes, AssetProvider, AssetStatus, PackageRoots},
    patch::{CustomTagSpec, MountOptions},
};
use fret_grid::{Cell, DATA_GRID_TAG, GridItem, GridMounts, GridSlot};
use fret_render::Color;
use fret_syntax::{
    SyntaxKind,
    ast::{self, AstNode},
};
use fret_table::{DATA_TABLE_TAG, Tables};
#[cfg(feature = "registry-goldens")]
use fret_test::golden::{GoldenRenderer, GoldenTolerance};
use fret_test::{Finder, FretTester, check_a11y_invariants};

#[path = "registries/accessibility.rs"]
mod accessibility;
#[path = "registries/app_gallery.rs"]
mod app_gallery;
#[path = "fixtures/app_live.rs"]
mod app_live;
#[path = "registries/component_behavior.rs"]
mod component_behavior;
#[path = "fixtures/cpu_preview.rs"]
mod cpu_preview;
#[cfg(not(target_arch = "wasm32"))]
#[path = "../../fret-test/tests/zag_matrix_app/live_access.rs"]
mod live_access;
#[path = "registries/selection.rs"]
mod selection;
#[path = "registries/studio_tokens.rs"]
mod studio_tokens;
#[path = "registries/style_scope.rs"]
mod style_scope;
#[path = "registries/visual_qa.rs"]
mod visual_qa;
// Run the Zag cases that use the vertical kit dev dependencies in this existing binary.
#[cfg(not(target_arch = "wasm32"))]
#[path = "../../fret-test/tests/zag_matrix_app/vertical_kits.rs"]
mod zag_app_vertical_kits;
#[cfg(not(target_arch = "wasm32"))]
#[path = "../../fret-test/tests/zag_matrix_studio/canvas.rs"]
mod zag_studio_canvas;

fn tags() -> Vec<CustomTagSpec> {
    fret_base::CONTROL_TAGS
        .iter()
        .copied()
        .chain(fret_datetime::mount::DATETIME_TAGS.iter().copied())
        .chain([
            DATA_TABLE_TAG,
            DATA_GRID_TAG,
            fret_inspector::ModelInspectorParts::TAG_SPEC,
            fret_inspector::color::ColorPickerParts::tag("hdr_color_picker"),
            fret_inspector::asset::ASSET_PICKER_TAG,
        ])
        .chain(fret_devtools::DevToolsParts::TAGS.iter().copied())
        .chain(fret_game::mount::GAME_TAGS.iter().copied())
        .chain([fret_graph::GRAPH_CANVAS_TAG])
        .chain(fret_timeline::TIMELINE_TAGS.iter().copied())
        .collect()
}

fn mount_registry_fixture(
    registry: &'static str,
    entry: &str,
    source: String,
    size: (f32, f32),
    store: DataStore,
) -> FretTester {
    let mut pack = RegistryFixture::read(registry);
    pack.replace("fixture.fret", source);
    mount_registry_blueprint(registry, entry, pack.load("fixture.fret"), size, store)
}

fn mount_registry_blueprint(
    registry: &str,
    entry: &str,
    blueprint: UiBlueprint,
    size: (f32, f32),
    store: DataStore,
) -> FretTester {
    let mut tester = FretTester::mount_with_options(
        blueprint,
        entry,
        size,
        &tags(),
        store,
        MountOptions {
            track_changes: true,
            ..Default::default()
        },
    )
    .unwrap();
    if registry == "app" {
        register_app_fonts(&mut tester);
    }
    tester
}
enum ExpectedWrite {
    Base(UiValue),
    AtomicBase,
    Native,
}

fn accept_write(
    ui: &mut FretTester,
    source: NodeId,
    path: fret_core::PathId,
    expected: impl Into<UiValue>,
    writer: ExpectedWrite,
    (source_kind, reason): (ChangeSource, ChangeReason),
) {
    let output = ui.take_output();
    let Some(action @ UiAction::SetPath { tx, .. }) = output.actions.last() else {
        panic!("expected a terminal write, got {:?}", output.actions);
    };
    let value = expected.into();
    let make_write = |phase, value| UiAction::SetPath {
        source,
        path,
        mode: EditMode::Absolute(value),
        phase,
        source_kind,
        reason,
        seat: SeatId::PRIMARY,
        surface: ui.tree.surface_origin(ui.root()),
        tx: *tx,
        channel: None,
    };
    let expects_receipt = !matches!(writer, ExpectedWrite::Native);
    let commit = make_write(EditPhase::Commit, value.clone());
    let expected = match writer {
        ExpectedWrite::Base(baseline) => vec![make_write(EditPhase::Begin, baseline), commit],
        ExpectedWrite::AtomicBase | ExpectedWrite::Native => vec![commit],
    };
    assert_eq!(output.actions, expected);
    assert!(ui.store.set(path, value.clone()));
    let revision = ui.store.revision(path).unwrap();
    let acknowledged = ui.acknowledge_base_write(
        action,
        fret_base::WriteOutcome::Accepted {
            canonical: value,
            revision,
        },
    );
    assert_eq!(acknowledged, expects_receipt);
    ui.pump(Duration::ZERO).unwrap();
}

fn attach_outliner(ui: &mut FretTester) {
    let outline = keyed(ui, "outline");
    ui.with_mount(|tree, store, base, _| {
        let id = base.control(outline).unwrap();
        let rows: Vec<_> = store
            .get(store.find_path("gallery.outliner").unwrap())
            .and_then(UiValue::as_list)
            .unwrap()
            .iter()
            .map(|value| {
                let UiValue::Object(fields) = value else {
                    panic!("expected an outliner row")
                };
                let key = fields["id"].as_str().unwrap();
                let mut row = fret_base::TreeRow::new(key, fields["label"].as_str().unwrap());
                row.parent = fields["parent"].as_str().map(Into::into);
                row.expanded = key == "scene";
                row
            })
            .collect();
        base.set_tree_view_rows(tree, store, id, rows).unwrap();
    })
    .unwrap();
}

fn outliner(ui: &FretTester) -> &fret_base::TreeView {
    ui.base
        .tree_view(ui.base.control(keyed(ui, "outline")).unwrap())
        .unwrap()
}

#[test]
fn studio_outliner_prefers_its_own_namespaced_row_and_accepts_qualified_overrides() {
    let mut pack = RegistryFixture::read("studio");
    pack.replace(
        "custom_row.fret",
        r#"@fret(1)

export component OutlinerRow() {
    state row_key: String = ""
    state label: String = ""
    frame &custom_row(key: "custom_row") as part item {
        text &label(label, key: "label")
    }
}
"#
        .into(),
    );
    pack.replace(
        "fixture.fret",
        r#"@fret(1)

import "@fret_ui/studio/components/tree_outliner.fret" as studio

import "./custom_row.fret" as custom

extern selection: List<RowKey>

export component DefaultRow() {
    studio::TreeOutliner(selection: selection)
}

export component QualifiedRow() {
    studio::TreeOutliner(selection: selection, row_template: "custom::OutlinerRow")
}

export component TreeOutlinerRow() {
    state row_key: String = ""
    state label: String = ""
    frame &host_row() as part item {
        text &label(label, key: "label")
    }
}
"#
        .into(),
    );
    let module = pack.load("fixture.fret").compile(&tags()).unwrap();
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let mut base = fret_base::BaseRuntime::default();
    let key = "scene".into();
    let [first, second] = [
        (
            "DefaultRow",
            "First scene",
            "studio::TreeOutlinerRow",
            "row",
        ),
        (
            "QualifiedRow",
            "Second scene",
            "custom::OutlinerRow",
            "custom_row",
        ),
    ]
    .map(|(entry, title, template, row_id)| {
        let mount = module
            .mount(
                &mut tree,
                &mut store,
                entry,
                MountOptions {
                    track_changes: true,
                    ..Default::default()
                },
            )
            .unwrap();
        base.attach(&mut tree, &mut store, &mount).unwrap();
        let outline = tree.find_by_key(mount.root(), "outline").unwrap();
        let authored = mount.active_prop(&store, outline, "row-template").unwrap();
        assert_eq!(
            mount.resolve_entry_template(outline, authored.as_str().unwrap()),
            Some(template),
            "{entry}: {authored:?}",
        );
        let id = base.control(outline).unwrap();
        base.set_tree_view_rows(
            &mut tree,
            &mut store,
            id,
            [fret_base::TreeRow::new("scene", title)],
        )
        .unwrap();
        let view = base.tree_view(id).unwrap();
        let row = view
            .row_node("scene")
            .unwrap_or_else(|| panic!("{entry} has no row"));
        assert_eq!(tree.key(row), Some(row_id));
        let row_mount = view.row_mount(&key).unwrap();
        let label = tree.find_by_key(row_mount.root(), "label").unwrap();
        assert!(Arc::ptr_eq(row_mount.module(), &module));
        assert_eq!(row_mount.presenting_surface(), mount.root());
        assert_eq!(
            tree.text_content(label).map(|text| text.as_str()),
            Some(title)
        );
        assert_eq!(
            tree.semantic_node(row).unwrap().role,
            SemanticsRole::TreeItem
        );
        let path = view.row_path(&key, "label").unwrap();
        (mount, row, path)
    });
    assert_ne!(first.1, second.1);
    assert_ne!(first.2, second.2);
    assert_eq!(
        store.get(first.2).and_then(UiValue::as_str),
        Some("First scene")
    );
    assert_eq!(
        store.get(second.2).and_then(UiValue::as_str),
        Some("Second scene")
    );
}

const MONO: &[u8] = include_bytes!("../../fret-test/tests/fixtures/FiraMono-subset.ttf");
const INTER: &[u8] = include_bytes!("../assets/fret-ui-app/fonts/InterVariable.ttf");
const JETBRAINS_MONO: &[u8] =
    include_bytes!("../assets/fret-ui-app/fonts/JetBrainsMonoVariable.ttf");
const TOKENS: [&str; 36] = [
    "surface.base",
    "surface.raised",
    "surface.elevated",
    "surface.overlay",
    "surface.input",
    "text.primary",
    "text.secondary",
    "text.muted",
    "text.disabled",
    "text.on_accent",
    "accent.primary",
    "accent.hover",
    "accent.active",
    "accent.subtle",
    "border.subtle",
    "border.default",
    "border.strong",
    "border.focus",
    "status.info",
    "status.success",
    "status.warning",
    "status.danger",
    "space.xs",
    "space.sm",
    "space.md",
    "space.lg",
    "space.xl",
    "radius.sm",
    "radius.md",
    "radius.lg",
    "radius.pill",
    "font.ui",
    "font.mono",
    "font.size_sm",
    "font.size_md",
    "font.size_lg",
];
const APP_FILES: &[&str] = &[
    "button",
    "badge",
    "card",
    "field",
    "checkbox",
    "switch",
    "slider",
    "scroll_area",
    "select",
    "dialog",
    "popover",
    "tooltip",
    "menu",
    "tabs",
    "accordion",
    "toast",
    "command_palette",
    "data_table",
    "data_grid",
    "overlay_motion",
    "separator",
    "text_area",
    "password_input",
    "pin_input",
    "segmented_control",
    "radio_group",
    "combobox",
    "search_input",
    "progress",
    "alert",
    "empty_state",
    "kbd",
    "tag",
    "confirm_dialog",
    "avatar",
    "breadcrumb",
    "button_group",
    "checkbox_group",
    "edge_overlays",
    "fieldset",
    "form",
    "pagination",
    "skeleton",
    "toggle",
    "toolbar",
    "carousel",
    "file_dropzone",
    "stepper",
    "calendar",
    "date_field",
    "date_picker",
    "date_time_picker",
    "time_picker",
];
const STUDIO_FILES: [&str; 24] = [
    "inspector_section",
    "property_row",
    "scrub_number",
    "vec3_row",
    "vec_rows",
    "tree_outliner",
    "asset_grid",
    "log_console",
    "dock_tab_bar",
    "tool_strip",
    "status_bar",
    "context_menu",
    "menu_bar",
    "split_panel",
    "breadcrumb",
    "icon_button",
    "toggle_button",
    "color_picker_popover",
    "asset_picker_popover",
    "canvas_editors",
    "command_palette",
    "data_table",
    "node_graph",
    "timeline_editor",
];
#[cfg(feature = "registry-goldens")]
fn path(name: &str) -> PathBuf {
    std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(name)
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

fn gallery_data() -> DataStore {
    let mut store = DataStore::new();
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
    set_list(
        &mut store,
        "gallery.commands",
        [("png", "Export PNG"), ("jpeg", "Export JPEG")]
            .map(|(id, label)| record([("id", text(id)), ("label", text(label))])),
    );
    set_list(
        &mut store,
        "gallery.export_columns",
        [(1u64, "File"), (2u64, "Status")]
            .map(|(id, label)| record([("id", id.into()), ("label", text(label))])),
    );
    set_list(
        &mut store,
        "gallery.quality_options",
        [(1u64, "Draft"), (2u64, "Balanced"), (3u64, "High")].map(|(id, label)| {
            record([
                ("id", id.into()),
                ("label", text(label)),
                ("disabled", false.into()),
            ])
        }),
    );
    set_list(
        &mut store,
        "gallery.menu_items",
        [
            (1u64, "Duplicate", "D", false),
            (2u64, "Export", "E", false),
            (3u64, "Archive", "A", true),
        ]
        .map(|(id, label, shortcut, disabled)| {
            record([
                ("id", id.into()),
                ("label", text(label)),
                ("shortcut", text(shortcut)),
                ("icon", UiValue::Null),
                ("variant", text("default")),
                ("disabled", UiValue::Bool(disabled)),
                ("checked", UiValue::Null),
                ("default_checked", UiValue::Null),
                ("group", UiValue::Null),
                ("kind", text("item")),
                ("separator", false.into()),
                ("close_on_select", UiValue::Null),
                ("items", UiValue::List(Vec::new().into())),
            ])
        }),
    );
    set_list(
        &mut store,
        "gallery.tabs",
        [
            (
                1u64,
                "Overview",
                "Inspect the current project and its recent exports.",
            ),
            (2u64, "History", "Review changes to your workspace."),
        ]
        .map(|(id, label, content)| {
            record([
                ("id", id.into()),
                ("label", text(label)),
                ("content", text(content)),
                ("disabled", false.into()),
                ("closable", false.into()),
            ])
        }),
    );
    set_list(
        &mut store,
        "gallery.accordion",
        [
            (
                1u64,
                "Export options",
                "PNG previews use the current display profile.",
            ),
            (
                2u64,
                "Metadata",
                "The project name is added to exported previews.",
            ),
        ]
        .map(|(id, label, content)| {
            record([
                ("id", id.into()),
                ("label", text(label)),
                ("content", text(content)),
                ("disabled", false.into()),
            ])
        }),
    );
    set_list(
        &mut store,
        "gallery.exports",
        [(1u64, "Review.png", "Ready"), (2u64, "Draft.jpeg", "Saved")].map(|(id, name, status)| {
            record([
                ("id", id.into()),
                (
                    "cells",
                    UiValue::List(
                        [
                            record([("id", 1u64.into()), ("label", text(name))]),
                            record([("id", 2u64.into()), ("label", text(status))]),
                        ]
                        .into(),
                    ),
                ),
            ])
        }),
    );
    let password = store.path("gallery.password");
    assert!(store.set_privacy(password, PathPrivacy::Secret));
    assert!(store.set(password, text("")));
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
    set_list(
        &mut store,
        "gallery.log",
        [
            ("one", "09:41:02", "info", "Info", "Scene loaded"),
            ("two", "09:41:03", "warning", "Warn", "Texture pack offline"),
            ("three", "09:41:04", "info", "Info", "Using local preview"),
        ]
        .map(|(id, time, level, level_label, message)| {
            record([
                ("id", text(id)),
                ("time", text(time)),
                ("level", text(level)),
                ("level_label", text(level_label)),
                ("message", text(message)),
            ])
        }),
    );
    store
}

struct RegistryFixture {
    assets: BTreeMap<String, (Arc<[u8]>, u64)>,
    kind: &'static str,
    builtin: fret_ui_assets::BuiltinAssetProvider,
}

impl RegistryFixture {
    fn read(kind: &'static str) -> Self {
        let mut builtin = fret_ui_assets::BuiltinAssetProvider::new();
        let id = format!("@fret_ui/{kind}");
        let prefix = format!("{id}/src/");
        let package = builtin
            .manifest()
            .packages
            .iter()
            .find(|package| package.package_id == id)
            .unwrap();
        let assets = package
            .assets
            .iter()
            .filter_map(|entry| {
                let local = entry.uri.strip_prefix(&prefix)?;
                let AssetStatus::Ready { bytes, rev } = builtin.fetch(&entry.uri) else {
                    panic!("missing {}", entry.uri);
                };
                Some((local.to_owned(), (Arc::from(bytes.as_ref()), rev)))
            })
            .collect();
        Self {
            assets,
            kind,
            builtin,
        }
    }

    fn relative<'a>(&self, uri: &'a str) -> Option<&'a str> {
        if uri.starts_with('@') {
            uri.strip_prefix("@fret_ui/")?
                .strip_prefix(self.kind)?
                .strip_prefix("/src/")
        } else {
            Some(uri)
        }
    }

    fn replace(&mut self, relative: &str, source: String) {
        let rev = self
            .assets
            .get(relative)
            .map_or(1, |(_, rev)| rev.wrapping_add(1));
        self.assets
            .insert(relative.into(), (source.into_bytes().into(), rev));
    }

    #[track_caller]
    fn load(&self, name: &str) -> UiBlueprint {
        if name.starts_with('@') {
            let project = package_fixtures::project(name, |uri| {
                self.assets
                    .get(self.relative(uri.as_str())?)
                    .map(|(bytes, _)| bytes.to_vec())
            });
            return package_fixtures::blueprint(&project);
        }
        let source = std::str::from_utf8(&self.assets[name].0).unwrap();
        let imports = self
            .assets
            .iter()
            .filter(|(path, _)| path.as_str() != name)
            .map(|(path, (bytes, _))| {
                let uri = format!("@fret_ui/{}/src/{path}", self.kind);
                let key = if self.builtin.revision(&uri).is_some() {
                    uri
                } else {
                    format!("src/{path}")
                };
                (key, std::str::from_utf8(bytes).unwrap())
            })
            .collect::<Vec<_>>();
        let files = imports
            .iter()
            .map(|(uri, source)| (uri.as_str(), *source))
            .collect::<Vec<_>>();
        package_fixtures::fixture_with_files(source, &files)
    }
}

impl AssetProvider for RegistryFixture {
    fn package_roots(&self) -> &PackageRoots {
        self.builtin.package_roots()
    }

    fn fetch(&mut self, uri: &str) -> AssetStatus {
        if let Some((bytes, rev)) = self.relative(uri).and_then(|uri| self.assets.get(uri)) {
            return AssetStatus::Ready {
                bytes: AssetBytes::Shared(Arc::clone(bytes)),
                rev: *rev,
            };
        }
        self.builtin.fetch(uri)
    }

    fn revision(&self, uri: &str) -> Option<u64> {
        self.assets
            .get(self.relative(uri).unwrap_or(uri))
            .map(|(_, rev)| *rev)
            .or_else(|| self.builtin.revision(uri))
    }
}

const DUAL_SIZE: [u32; 2] = [888, 648];

fn dual_registry() -> (FretTester, fret_data::PathId, NodeId) {
    let source = package_fixtures::load("@fret_ui/stories/src/coexistence.fret");
    let mut tester = FretTester::mount_with_options(
        source,
        "Story",
        (DUAL_SIZE[0] as f32, DUAL_SIZE[1] as f32),
        &tags(),
        gallery_data(),
        MountOptions {
            track_changes: true,
            ..Default::default()
        },
    )
    .unwrap();
    let scheme = tester
        .store
        .surface_environment_path(tester.tree.id(), tester.root(), "$env.color-scheme")
        .unwrap();
    assert!(tester.store.set(scheme, text("dark")));
    attach_outliner(&mut tester);
    register_mono(&mut tester);
    tester.pump(Duration::ZERO).unwrap();
    let trigger = keyed(&tester, "dialog_trigger");
    tester.click(&Finder::Key("dialog_trigger"), true).unwrap();
    let output = tester.take_output();
    assert_trigger(&tester, &output.actions, trigger, "preview.settings.open");
    let open = mounted_path(&tester, "settings_open");
    assert!(tester.store.set(open, UiValue::Bool(true)));
    tester.pump(Duration::ZERO).unwrap();
    let dialog = keyed(&tester, "dialog_panel");
    assert_eq!(tester.tree.layer_surface(dialog), Some(tester.root()));
    assert_eq!(
        tester.tree.semantic_node(dialog).unwrap().role,
        SemanticsRole::Dialog
    );
    (tester, scheme, dialog)
}

#[test]
fn dark_and_light_switch_in_one_window_without_density_or_focus_bleed() {
    let (mut tester, scheme, dialog) = dual_registry();
    let [studio] = tester.tree.children(tester.root()) else {
        panic!("expected one window under the surface root");
    };
    let studio = *studio;
    let [project] = Finder::Key("input")
        .within(Finder::Key("dialog_panel"))
        .find(&tester.snapshot())
        .try_into()
        .unwrap();
    let [exposure] = Finder::Label("Exposure")
        .and(Finder::Role(SemanticsRole::SpinButton))
        .find(&tester.snapshot())
        .try_into()
        .unwrap();
    let studio_row =
        std::iter::successors(tester.tree.parent(exposure), |&id| tester.tree.parent(id))
            .find(|&id| tester.tree.key(id) == Some("property"))
            .unwrap();
    let studio_row_height = tester.tree.bounds(studio_row).unwrap().height;
    assert!(
        studio_row_height > 24.0,
        "the status line needs room below the editor"
    );
    let frame = tester.tree.parent(project).unwrap();
    for (color_scheme, app_rgb, studio_rgb) in [
        ("dark", [34, 34, 34], [27, 27, 27]),
        ("light", [255, 255, 255], [223, 223, 227]),
        ("dark", [34, 34, 34], [27, 27, 27]),
    ] {
        let _ = tester.store.set(scheme, text(color_scheme));
        tester.tree.set_focus(Some(project));
        tester.pump(Duration::ZERO).unwrap();
        let color = |[red, green, blue]: [u8; 3]| Color::from_srgb8(red, green, blue, 255);
        assert_eq!(
            tester.tree.style(dialog).unwrap().background,
            color(app_rgb)
        );
        assert_eq!(
            tester.tree.style(studio).unwrap().background,
            color(studio_rgb)
        );
        assert_eq!(tester.tree.bounds(frame).unwrap().height, 32.0);
        assert_eq!(
            tester.tree.bounds(studio_row).unwrap().height,
            studio_row_height
        );
        assert_eq!(tester.tree.focused(), Some(project));
        check_a11y_invariants(&tester.snapshot()).unwrap();
    }
    tester
        .click(
            &Finder::Key("input").within(Finder::Key("dialog_panel")),
            true,
        )
        .unwrap();
    assert!(tester.tree.is_text_editing(project));
    let stroke = KeyStroke::logical(KeyCode::Escape, Default::default());
    assert!(
        tester
            .dispatch(InputEvent::KeyDown {
                stroke: stroke.clone(),
                repeat: false
            })
            .consumed
    );
    let output = tester.take_output();
    assert_trigger(&tester, &output.actions, dialog, "preview.settings.close");
    assert!(tester.tree.layers().contains(dialog));
    assert!(tester.tree.is_text_editing(project));
    assert_eq!(tester.tree.focused(), Some(project));
    assert!(tester.dispatch(InputEvent::KeyUp { stroke }).consumed);
    let open = mounted_path(&tester, "settings_open");
    assert!(tester.store.set(open, false.into()));
    tester.pump(Duration::from_millis(200)).unwrap();
    assert!(!tester.tree.is_text_editing(project));
    assert!(!tester.tree.layers().contains(dialog));
    assert_eq!(
        tester.tree.focused(),
        Some(keyed(&tester, "dialog_trigger"))
    );
    assert_eq!(tester.store.get(open), Some(&UiValue::Bool(false)));
}

#[cfg(feature = "registry-goldens")]
#[test]
fn dual_registry_goldens_keep_both_palettes_in_the_same_surface() {
    let (mut tester, scheme, _) = dual_registry();
    let mut renderer = GoldenRenderer::new().unwrap();
    for color_scheme in ["dark", "light"] {
        let _ = tester.store.set(scheme, text(color_scheme));
        tester.pump_until_settled().unwrap();
        assert!(
            tester
                .draw_list()
                .glyphs()
                .iter()
                .all(|glyph| glyph.key.glyph_id != 0)
        );
        let capture = renderer.capture(&tester, DUAL_SIZE).unwrap();
        capture
            .assert_golden(
                &path(&format!(
                    "../fret-test/tests/goldens/dual-{color_scheme}.png"
                )),
                GoldenTolerance {
                    // Allows ±3 UNORM8 LSB variance between Apple Metal and Vulkan linear-to-sRGB ROP rounding.
                    max_channel_delta: 3,
                    max_differing_pixels: 32,
                },
            )
            .unwrap();
    }
}

fn token_key(key: ast::TokenKey) -> String {
    let token = key.spelling().unwrap();
    fret_syntax::decode_string_literal(token.text()).unwrap_or_else(|| token.text().to_owned())
}

fn schema_keys(tokens: &ast::Tokens) -> BTreeSet<String> {
    fn collect(group: ast::TokenGroup, prefix: &str, keys: &mut BTreeSet<String>) {
        let prefix = format!("{prefix}{}.", token_key(group.key().unwrap()));
        for field in group.fields() {
            assert!(keys.insert(format!("{prefix}{}", token_key(field.key().unwrap()))));
        }
        for child in group.groups() {
            collect(child, &prefix, keys);
        }
    }

    let mut keys = BTreeSet::new();
    for field in tokens.fields() {
        assert!(keys.insert(token_key(field.key().unwrap())));
    }
    for group in tokens.groups() {
        collect(group, "", &mut keys);
    }
    keys
}

#[test]
fn catalogs_parse_every_file_and_include_the_canonical_tokens() {
    for (kind, base, schema, required) in [
        ("app", "light", "AppTokens", APP_FILES),
        ("studio", "dark", "StudioTokens", STUDIO_FILES.as_slice()),
    ] {
        let pack = RegistryFixture::read(kind);
        for (file, (bytes, _)) in &pack.assets {
            let source = std::str::from_utf8(bytes).unwrap();
            let parsed = fret_syntax::parse(source);
            assert!(parsed.is_ok(), "{kind}/{file}: {:?}", parsed.diagnostics());
            let module = ast::Module::cast(parsed.root()).unwrap();
            if *file == format!("themes/{base}.fret") {
                let tokens = module.tokens().next().unwrap();
                assert_eq!(tokens.name().unwrap().syntax().text(), schema);
                let names = schema_keys(&tokens);
                for token in TOKENS
                    .into_iter()
                    .chain(["status.info_tint", "shadow.overlay"])
                {
                    assert!(names.contains(token), "{kind}/{file}: missing {token}");
                }
            }
            if file == "themes/density.fret" {
                assert_eq!(module.themes().count(), 3);
            }
            if file.starts_with("components/") {
                for token in module
                    .syntax()
                    .descendants()
                    .filter_map(ast::Expr::cast)
                    .filter_map(|expr| ast::token(expr.syntax(), SyntaxKind::Color))
                {
                    // Transparent paint establishes an empty resting layer for state changes.
                    let color = Color::from_hex(token.text()).unwrap();
                    assert_eq!(
                        color.a,
                        0.0,
                        "{kind}/{file}: unthemed color {}",
                        token.text()
                    );
                }
            }
        }
        let catalog =
            package_fixtures::project(&format!("@fret_ui/{kind}/src/index.fret"), |_| None);
        package_fixtures::blueprint(&catalog)
            .compile(&tags())
            .unwrap();
        for name in required {
            let uri = format!("@fret_ui/{kind}/src/components/{name}.fret");
            assert!(
                catalog
                    .source_file_ids()
                    .any(|(_, source)| source.uri() == uri),
                "{uri} is missing from the catalog"
            );
        }
        let uris: Vec<String> = pack
            .assets
            .keys()
            .filter(|file| !file.starts_with("stories/"))
            .map(|file| format!("@fret_ui/{kind}/src/{file}"))
            .collect();
        let all_tags = tags();
        let next = std::sync::atomic::AtomicUsize::new(0);
        let workers = std::thread::available_parallelism()
            .map_or(4, |count| count.get().min(8))
            .min(uris.len().max(1));
        std::thread::scope(|scope| {
            for _ in 0..workers {
                let pack = &pack;
                let uris = &uris;
                let all_tags = &all_tags;
                let next = &next;
                scope.spawn(move || {
                    while let Some(uri) = {
                        let idx = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        uris.get(idx)
                    } {
                        pack.load(uri)
                            .compile(all_tags)
                            .unwrap_or_else(|error| panic!("{uri}: {error}"));
                    }
                });
            }
        });
    }
}

fn key(tester: &mut FretTester, key: KeyCode) {
    tester.dispatch(InputEvent::KeyDown {
        stroke: KeyStroke {
            physical_key: None,
            key,
            modifiers: Default::default(),
        },
        repeat: false,
    });
}

fn assert_trigger(tester: &FretTester, actions: &[UiAction], node: NodeId, name: &str) {
    assert!(
        matches!(actions, [UiAction::Trigger { source, action, .. }]
        if *source == node && tester.store.action_interner().resolve(*action) == Some(name)),
        "expected {name} from {node:?}, received {actions:?}"
    );
}

fn check_pointer_cue(tester: &mut FretTester, label: &str, action: &str, uri: &str) -> NodeId {
    let finder = Finder::Label(label).and(Finder::Role(SemanticsRole::Button));
    let [node] = finder.find(&tester.snapshot()).try_into().unwrap();
    tester.click(&finder, true).unwrap();
    let output = tester.take_output();
    assert_trigger(tester, &output.actions, node, action);
    let [cue] = output.cues.as_slice() else {
        panic!("unexpected cues: {:?}", output.cues)
    };
    assert_eq!((cue.source, cue.trigger), (node, CueTrigger::Click));
    assert_eq!(cue.cue, CueId(uri.into()));
    assert_eq!(cue.haptic, HapticKind::Light);
    node
}

fn register_mono(tester: &mut FretTester) {
    let fonts = tester.text_cache().font_collection_mut();
    let registered = fonts.register_fonts(Blob::new(Arc::new(MONO)), None);
    assert_eq!(registered.len(), 1);
    for generic in [GenericFamily::UiMonospace, GenericFamily::Monospace] {
        let fallback: Vec<_> = fonts.generic_families(generic).collect();
        fonts.set_generic_families(
            generic,
            registered.iter().map(|(id, _)| *id).chain(fallback),
        );
    }
}

fn register_app_fonts(tester: &mut FretTester) {
    for bytes in [INTER, JETBRAINS_MONO] {
        assert_eq!(
            tester
                .text_cache()
                .register_font_blob(Blob::new(Arc::new(bytes))),
            1
        );
    }
}

#[test]
fn studio_gallery_monospace_label_paints_fira_mono_for_both_generics() {
    let mut pack = RegistryFixture::read("studio");
    let palette = "themes/dark.fret";
    let source = std::str::from_utf8(&pack.assets[palette].0)
        .unwrap()
        .to_owned();
    for family in ["ui-monospace", "monospace"] {
        pack.replace(palette, source.replace("ui-monospace, monospace", family));
        let tester = mount_gallery(
            revision(&mut pack, "dark", STUDIO_SIZE, "", false),
            STUDIO_SIZE,
            false,
        );
        let kicker = keyed(&tester, "gallery_kicker");
        let bounds = tester.tree.visual_bounds(kicker).unwrap();
        let glyphs = visual_qa::text_glyphs(&tester)
            .filter(|(_, glyph)| bounds.contains(glyph.x, glyph.y))
            .collect::<Vec<_>>();
        assert_eq!(glyphs.len(), "FRET / STUDIO".len(), "{family}");
        for (_, glyph) in glyphs {
            let font = tester.glyph_font(glyph.key.font_id).unwrap();
            assert!(
                font.face.data.as_ref() == MONO,
                "{family} did not paint Fira Mono"
            );
        }
    }
}

fn keyed(tester: &FretTester, key: &str) -> NodeId {
    let [node] = Finder::Key(key)
        .find(&tester.snapshot())
        .try_into()
        .unwrap_or_else(|found: Vec<_>| panic!("expected one {key}, found {found:?}"));
    node
}

#[track_caller]
fn gallery_section(tester: &FretTester) -> fret_data::PathId {
    let [group] = Finder::Label("Gallery section")
        .and(Finder::Role(SemanticsRole::RadioGroup))
        .find(&tester.snapshot())
        .try_into()
        .expect("one Gallery section selector");
    tester
        .mounted()
        .unwrap()
        .write_binding(group, "value")
        .expect("Gallery section binding")
        .path
}

fn revision(
    pack: &mut RegistryFixture,
    theme: &str,
    size: [u32; 2],
    prefix: &str,
    aliased: bool,
) -> UiBlueprint {
    revision_with_content(pack, theme, size, prefix, aliased, "")
}

fn revision_with_content(
    pack: &mut RegistryFixture,
    theme: &str,
    [width, height]: [u32; 2],
    prefix: &str,
    aliased: bool,
    extra: &str,
) -> UiBlueprint {
    let prefix = if prefix.is_empty() {
        format!("@fret_ui/{}/", pack.kind)
    } else {
        prefix.to_owned()
    };
    let (import, namespace) = if aliased {
        (format!("import \"{prefix}gallery.fret\" as ui"), "ui::")
    } else {
        (
            format!("import {{ Gallery }} from \"{prefix}gallery.fret\""),
            "",
        )
    };
    let theme = theme.replace('-', "_");
    let (theme_import, main_theme, surface, gallery_args) = match pack.kind {
        "app" => (
            format!(
                "import {{ {theme} }} from \"@fret_ui/app/themes/{theme}.fret\"\nimport {{ AppTokens }} from \"@fret_ui/app/themes/light.fret\""
            ),
            theme.clone(),
            "$AppTokens.surface.base",
            "hosted_collections: true".to_owned(),
        ),
        "studio" => {
            let (theme, choice) = match theme.as_str() {
                "light" => ("studio_light", "Light"),
                "high_contrast" => ("studio_high_contrast", "HighContrast"),
                "slate_dark" => ("slate_dark", "Slate"),
                _ => ("studio_dark", "Dark"),
            };
            (
                format!(
                    "import {{ {theme} }} from \"{prefix}index.fret\"\nimport {{ StudioTokens }} from \"{prefix}themes/dark.fret\"\nimport {{ GalleryPalette }} from \"{prefix}gallery.fret\""
                ),
                theme.into(),
                "$StudioTokens.surface.base",
                "palette <=> palette".to_owned() + &format!("\n// {choice}"),
            )
        }
        _ => unreachable!(),
    };
    let (args, state) = if let Some((args, choice)) = gallery_args.split_once("\n// ") {
        (args, format!("state palette: GalleryPalette = .{choice}"))
    } else {
        (gallery_args.as_str(), String::new())
    };
    let extra_import = if extra.is_empty() {
        ""
    } else {
        "import { ScrollArea } from \"@fret_ui/app/components/scroll_area.fret\""
    };
    let source = format!(
        r#"@fret(1)
{import}
{theme_import}
{extra_import}
export component Fixture() {{
    {state}
    stack(key: "viewport", w: {width}px, h: {height}px, bg: {surface}) @theme(apply: {main_theme}) {{
        {namespace}Gallery &gallery({args})
        {extra}
    }}
}}
"#
    );
    pack.replace("fixture.fret", source);
    pack.load("fixture.fret")
}

fn live_component_sources<'a>(
    pack: &RegistryFixture,
    tester: &FretTester,
    blueprint: &'a UiBlueprint,
) -> BTreeSet<&'a str> {
    let mounted = tester.mounted().unwrap();
    mounted
        .live_nodes()
        .filter_map(|node| {
            let span = mounted.source_span(node)?;
            let asset = blueprint.dependencies.get(span.file_id as usize)?;
            pack.relative(asset.uri.as_str())
        })
        .collect()
}

fn all_components_are_live<'a>(
    components: impl Iterator<Item = &'a str>,
    active_sources: &BTreeSet<&str>,
) {
    let missing: Vec<_> = components
        .filter(|uri| {
            uri.starts_with("components/")
                && *uri != "components/overlay_motion.fret"
                && *uri != "components/outliner_row.fret"
        })
        .filter(|uri| !active_sources.contains(uri))
        .collect();
    assert!(missing.is_empty(), "no live nodes for {missing:?}");
}

#[test]
fn app_components_are_live_across_gallery_pages_and_catalog_fixture() {
    let mut pack = RegistryFixture::read("app");
    let gallery = revision(&mut pack, "light", APP_SIZE, "@fret_ui/app/", false);
    let mut ui = mount_gallery(gallery.clone(), APP_SIZE, false);
    let gallery_manifest = ui.mounted().unwrap().module().manifest("Fixture").unwrap();
    let section = gallery_section(&ui);
    let mut sources = BTreeSet::new();
    for page in 1u64..=3 {
        assert!(ui.store.commit_local_value(section, page.into()).is_some());
        ui.pump(Duration::ZERO).unwrap();
        if page == 2 {
            ui.click(
                &Finder::Label("Show transfer activity").and(Finder::Role(SemanticsRole::Switch)),
                true,
            )
            .unwrap();
            ui.pump(Duration::ZERO).unwrap();
        }
        sources.extend(live_component_sources(&pack, &ui, &gallery));
    }
    for token in TOKENS {
        let key = mounted_path(&ui, &format!("${token}"));
        assert_eq!(ui.store.origin(key), Some(PathOrigin::Token));
        assert!(!matches!(ui.store.get(key), None | Some(UiValue::Null)));
    }
    pack.replace(
        "app-live.fret",
        include_str!("fixtures/app_live.fret").into(),
    );
    let fixture = pack.load("app-live.fret");
    let mut ui = mount_registry_blueprint(
        "app",
        "Fixture",
        fixture.clone(),
        (720.0, 640.0),
        app_live::store(),
    );
    ui.pump(Duration::ZERO).unwrap();
    sources.extend(live_component_sources(&pack, &ui, &fixture));
    let stories = [
        (
            pack.load("@fret_ui/stories/app/controls.fret"),
            (720.0, 760.0),
        ),
        (
            pack.load("@fret_ui/stories/app/datetime.fret"),
            (768.0, 440.0),
        ),
        (
            pack.load("@fret_ui/stories/app/pin_input.fret"),
            (560.0, 544.0),
        ),
        (
            pack.load("@fret_ui/stories/app/tag_input.fret"),
            (560.0, 420.0),
        ),
        (
            pack.load("@fret_ui/stories/app/overlays.fret"),
            (720.0, 760.0),
        ),
    ];
    let story_manifests: Vec<_> = stories
        .iter()
        .map(|(blueprint, size)| {
            let mut ui = mount_registry_blueprint(
                "app",
                "Story",
                blueprint.clone(),
                *size,
                DataStore::new(),
            );
            ui.pump(Duration::ZERO).unwrap();
            sources.extend(live_component_sources(&pack, &ui, blueprint));
            ui.mounted().unwrap().module().manifest("Story").unwrap()
        })
        .collect();
    all_components_are_live(pack.assets.keys().map(String::as_str), &sources);

    // Several exported components share a file, so also check that each is used.
    let fixture_manifest = ui.mounted().unwrap().module().manifest("Fixture").unwrap();
    let mounted_templates: BTreeSet<_> = gallery_manifest
        .templates
        .iter()
        .chain(&fixture_manifest.templates)
        .chain(
            story_manifests
                .iter()
                .flat_map(|manifest| &manifest.templates),
        )
        .map(|entry| {
            entry
                .name
                .rsplit("::")
                .next()
                .unwrap_or(entry.name.as_str())
        })
        .collect();
    for component in fixture.declarations("template").filter(|node| {
        node.exported
            && fixture
                .dependencies
                .get(node.span.file_id as usize)
                .and_then(|asset| pack.relative(asset.uri.as_str()))
                .is_some_and(|uri| uri.starts_with("components/"))
    }) {
        let name = component.arg(0).and_then(|entry| entry.as_str()).unwrap();
        assert!(
            mounted_templates.contains(name),
            "missing App template {name}"
        );
    }
}

fn mount_gallery(blueprint: UiBlueprint, size: [u32; 2], rtl: bool) -> FretTester {
    mount_gallery_with_options(blueprint, size, rtl, MountOptions::default())
}

fn mount_gallery_with_options(
    blueprint: UiBlueprint,
    size: [u32; 2],
    rtl: bool,
    options: MountOptions,
) -> FretTester {
    let mut tester = prepare_gallery(blueprint, size, rtl, options);
    tester.pump(Duration::ZERO).unwrap();
    check_registry_semantics(&tester);
    tester
}

fn prepare_gallery(
    blueprint: UiBlueprint,
    size: [u32; 2],
    rtl: bool,
    options: MountOptions,
) -> FretTester {
    let app = blueprint.dependencies.iter().any(|asset| {
        asset.uri.as_str().contains("fret-ui/app/") || asset.uri.as_str().contains("fret-ui-app/")
    }) || blueprint.dependencies.iter().any(|asset| {
        asset
            .uri
            .as_str()
            .ends_with("components/segmented_control.fret")
    });
    let mut tester = FretTester::mount_with_options(
        blueprint,
        "Fixture",
        (size[0] as f32, size[1] as f32),
        &tags(),
        gallery_data(),
        MountOptions {
            track_changes: true,
            ..options
        },
    )
    .unwrap();
    if tester.tree.find_by_key(tester.root(), "outline").is_some() {
        attach_outliner(&mut tester);
    }
    register_mono(&mut tester);
    if app {
        register_app_fonts(&mut tester);
    }
    if rtl {
        tester.store.set_system_locale(Some("ar"), Direction::Rtl);
    }
    tester
}

fn check_registry_semantics(tester: &FretTester) {
    let snapshot = tester.snapshot();
    if let Err(errors) = check_a11y_invariants(&snapshot) {
        for node in snapshot.nodes.iter().filter(|node| {
            errors
                .iter()
                .any(|error| error.starts_with(&format!("{:?}", node.id)))
        }) {
            eprintln!("{:?} {:?} {:?}", node.id, node.key, node.semantics);
        }
        panic!("{errors:?}");
    }
}

const APP_SIZE: [u32; 2] = [1220, 860];
const STUDIO_SIZE: [u32; 2] = [672, 560];

#[test]
fn slider_and_select_scoped_styles_pass_sandbox_and_binding_generation() {
    let mut pack = RegistryFixture::read("app");
    pack.replace(
        "controls.fret",
        r#"@fret(1)

import { light } from "@fret_ui/app/themes/light.fret"

import { Slider } from "@fret_ui/app/components/slider.fret"

import { Select } from "@fret_ui/app/components/select.fret"

extern level: Number

extern mode: RowKey?

extern readonly modes: List<String>

export component Main() {
    Slider(label: "Level", value <=> level)
    Select(label: "Mode", items: modes, value <=> mode)
}
"#
        .into(),
    );
    let source = pack.load("controls.fret");
    let manifest = source
        .clone()
        .compile(&tags())
        .unwrap()
        .manifest("Main")
        .unwrap();
    let expected = ["level", "mode", "modes"];
    let reads: BTreeSet<_> = manifest
        .read_paths
        .iter()
        .filter(|entry| !entry.instance_local && !entry.name.starts_with('$'))
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(reads, BTreeSet::from(expected));
    let writes: BTreeSet<_> = manifest
        .write_paths
        .iter()
        .map(|entry| entry.name.as_str())
        .collect();
    assert_eq!(writes, BTreeSet::from(["level", "mode"]));
    let bindings = fret_bindgen::generate(
        &source,
        &fret_bindgen::Options {
            entry: Some("Main".into()),
            custom_tags: tags(),
            ..Default::default()
        },
    )
    .unwrap()
    .code;
    assert!(
        expected
            .iter()
            .all(|path| bindings.contains(&format!("\"{path}\"")))
    );
    assert!(
        ["stop", "option", "value"]
            .into_iter()
            .all(|name| !bindings.contains(&format!("\"{name}\"")))
    );

    let id = MountId("mod.controls".into());
    let mut policy = SandboxPolicy::for_mount(id.clone());
    for path in expected {
        policy.allow_read(path);
    }
    policy.gpu_surface = Some(fret_data::GpuSurfaceBounds {
        attachment_extent: [256, 256],
        max_scale: 1.0,
        max_samples_per_pixel: std::num::NonZeroU32::MIN,
    });
    policy.allow_write("level");
    policy.allow_write("mode");
    for asset in [
        "@fret_ui/app/themes/light.fret",
        "@fret_ui/app/components/slider.fret",
        "@fret_ui/app/components/select.fret",
        "@fret_ui/app/components/scroll_area.fret",
        "@fret_ui/app/components/overlay_motion.fret",
        "@fret_ui/app/components/field.fret",
        "@fret_ui/icons/index.fret",
    ] {
        policy.allow_asset(asset);
    }
    let mut tree = UiTree::new();
    let mut store = DataStore::new();
    let level = store.key::<i64>("level");
    let _ = store.set_typed(level, 2);
    let mode = store.path("mode");
    let _ = store.set(mode, text("B"));
    set_list(&mut store, "modes", ["A", "B"].map(text));
    BlueprintDraft::new(pack.load("controls.fret"))
        .mount_with_tags(
            &mut tree,
            &mut store,
            "Main",
            MountOptions {
                namespace: Some(id),
                ..Default::default()
            },
            &policy,
            &tags(),
        )
        .unwrap();
}

#[test]
fn registries_preserve_live_nodes_and_focus_on_reload() {
    for (kind, size) in [("app", APP_SIZE), ("studio", STUDIO_SIZE)] {
        let mut pack = RegistryFixture::read(kind);
        let prefix = format!("@fret_ui/{kind}/");
        let extra = if kind == "app" {
            r#"
frame &reload_scroll(key: "reload_scroll", inset_end: 16px, offset_y: 16px, anchor: .bottom_start) {
    ScrollArea(visibility: "always", w: 160px, h: 72px) {
        frame &reload_scroll_content(w: 160px, h: 220px)
    }
}
"#
        } else {
            ""
        };
        let blueprint = revision_with_content(&mut pack, "light", size, &prefix, false, extra);
        let mut tester = prepare_gallery(
            blueprint.clone(),
            size,
            false,
            MountOptions {
                track_changes: true,
                ..Default::default()
            },
        );
        let mut tables = Tables::default();
        let mut grids = GridMounts::default();
        if kind == "app" {
            let section = gallery_section(&tester);
            assert!(
                tester
                    .store
                    .commit_local_value(section, 3u64.into())
                    .is_some()
            );
        }
        tester
            .pump_with_mount_deltas(Duration::ZERO, |tree, store, mount, delta| {
                tables.apply_delta(tree, store, Some(mount), delta, |_, _| {});
                assert!(
                    grids
                        .apply_delta(tree, store, Some(mount), delta, |_, _| {})
                        .is_empty()
                );
            })
            .unwrap();
        check_registry_semantics(&tester);
        if kind == "studio" {
            all_components_are_live(
                blueprint
                    .dependencies
                    .iter()
                    .filter_map(|asset| pack.relative(asset.uri.as_str())),
                &live_component_sources(&pack, &tester, &blueprint),
            );
            for token in TOKENS {
                let key = mounted_path(&tester, &format!("${token}"));
                assert_eq!(tester.store.origin(key), Some(PathOrigin::Token));
                assert!(!matches!(tester.store.get(key), None | Some(UiValue::Null)));
            }
        }
        let root = keyed(&tester, "viewport");
        let scroll_port = (kind == "app").then(|| {
            let viewport = reload_scroll_viewport(&tester);
            assert_eq!(tester.tree.bounds(viewport).unwrap().height, 72.0);
            assert!(tester.tree.set_scroll_offset(viewport, [0.0, 48.0]));
            viewport
        });
        if kind == "app" {
            assert!(tables.get(keyed(&tester, "data_table_viewport")).is_some());
        }
        let grid = if kind == "app" {
            "data_grid_viewport"
        } else {
            "grid"
        };
        assert!(grids.get(keyed(&tester, grid)).is_some());

        key(&mut tester, KeyCode::Tab);
        let focus = tester.tree.focused().unwrap();
        assert!(
            tester
                .tree
                .pseudo_state(focus)
                .contains(PseudoState::FOCUS_VISIBLE)
        );
        let active_spans: Vec<_> = tester
            .snapshot()
            .nodes
            .into_iter()
            .filter_map(|node| {
                let span = tester.mounted()?.source_span(node.id)?;
                let asset = blueprint.dependencies.get(span.file_id as usize)?;
                pack.relative(asset.uri.as_str())?
                    .starts_with("components/")
                    .then_some((node.id, span))
            })
            .collect();
        let edited_files: Vec<_> = pack
            .assets
            .iter()
            .filter(|(file, _)| file.starts_with("components/"))
            .map(|(file, (bytes, _))| {
                (
                    file.clone(),
                    format!("// Reloaded\n{}", std::str::from_utf8(bytes).unwrap()),
                )
            })
            .collect();
        for (file, updated) in edited_files {
            pack.replace(&file, updated);
        }
        let old_background = tester.tree.style(root).unwrap().background;
        for theme_file in ["themes/light.fret", "themes/dark.fret"] {
            let theme_source = std::str::from_utf8(&pack.assets[theme_file].0).unwrap();
            pack.replace(
                theme_file,
                theme_source
                    .lines()
                    .map(|line| {
                        if line.trim_start().starts_with("export surface.base:") {
                            "    export surface.base: Color = #010203"
                        } else {
                            line
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("\n"),
            );
        }
        let updated = revision_with_content(&mut pack, "light", size, &prefix, false, extra);
        tester
            .reload(updated)
            .unwrap_or_else(|error| panic!("{kind} reload: {error}"));
        tester.pump(Duration::ZERO).unwrap();
        assert_eq!(keyed(&tester, "viewport"), root);
        assert_eq!(tester.tree.focused(), Some(focus));
        if let Some(viewport) = scroll_port {
            assert_eq!(reload_scroll_viewport(&tester), viewport);
            assert_eq!(tester.tree.scroll_offset(viewport), [0.0, 48.0]);
        }
        assert_ne!(
            tester.tree.style(root).unwrap().background,
            old_background,
            "{kind}"
        );
        for (id, before) in active_spans {
            let after = tester
                .mounted()
                .unwrap()
                .source_span(id)
                .expect("component node survived reload");
            assert_eq!(after.file_id, before.file_id);
            assert_eq!(after.start, before.start + "// Reloaded\n".len());
        }
        assert!(tester.take_output().actions.is_empty());
        check_a11y_invariants(&tester.snapshot()).unwrap();
        tester.check_retained_paint().unwrap();
    }
}

fn reload_scroll_viewport(tester: &FretTester) -> NodeId {
    let [scope] = Finder::Key("reload_scroll")
        .find(&tester.snapshot())
        .try_into()
        .unwrap();
    tester
        .snapshot()
        .nodes
        .into_iter()
        .find(|node| {
            node.key.as_deref() == Some("scroll_area_viewport")
                && std::iter::successors(node.parent, |&parent| tester.tree.parent(parent))
                    .any(|node| node == scope)
        })
        .expect("reload scroll viewport")
        .id
}

#[track_caller]
fn mounted_path(tester: &FretTester, name: &str) -> fret_data::PathId {
    let mount = tester.mounted().unwrap();
    if let Some(path) = mount.state_path(None, name) {
        return path;
    }
    if let Some(path) = tester.store.find_path(&mount.namespace().qualify(name)) {
        return path;
    }
    let manifest = mount
        .module()
        .manifest("Fixture")
        .or_else(|_| mount.module().manifest("Main"))
        .unwrap();
    let local = name.rsplit("::").next().unwrap();
    let suffix = format!("::{local}");
    manifest
        .read_paths
        .iter()
        .chain(&manifest.write_paths)
        .filter(|entry| entry.name.starts_with("@local:") && entry.name.ends_with(&suffix))
        .find_map(|entry| {
            tester
                .store
                .find_path(&mount.namespace().qualify(&entry.name))
        })
        .unwrap_or_else(|| panic!("missing mounted path {name}"))
}

fn token(tester: &FretTester, name: &str) -> Color {
    let path = mounted_path(tester, name);
    let Some(UiValue::Color(color)) = tester.store.get(path) else {
        panic!("missing color token {name}")
    };
    *color
}

fn luminance(color: Color) -> f32 {
    0.2126 * color.r + 0.7152 * color.g + 0.0722 * color.b
}

fn composite_over(foreground: Color, background: Color) -> Color {
    let alpha = foreground.a;
    Color::from_linear(
        foreground.r * alpha + background.r * (1.0 - alpha),
        foreground.g * alpha + background.g * (1.0 - alpha),
        foreground.b * alpha + background.b * (1.0 - alpha),
        1.0,
    )
}

fn contrast_over(foreground: Color, background: Color) -> f32 {
    let ink = luminance(composite_over(foreground, background));
    let ground = luminance(background);
    (ink.max(ground) + 0.05) / (ink.min(ground) + 0.05)
}

#[test]
fn registry_palettes_separate_resting_borders_from_contrast_affordances() {
    for registry in ["app", "studio"] {
        for theme in ["light", "dark", "high-contrast"] {
            let tester = mount_registry_fixture(
                registry,
                "Fixture",
                format!(
                    r#"@fret(1)

import "@fret_ui/{registry}/themes/{theme_module}.fret"

export component Fixture() {{
    frame(bg: $surface.base)
}}
"#,
                    theme_module = theme.replace('-', "_"),
                ),
                (160.0, 32.0),
                DataStore::new(),
            );
            let paint = |name: &str| token(&tester, name);
            let check = |name: &str, ground, surface: &str, minimum| {
                let ratio = contrast_over(paint(name), ground);
                assert!(
                    ratio >= minimum,
                    "{registry}/{theme}: {name} over {surface} is {ratio:.2}:1, expected {minimum}:1"
                );
            };
            let input = paint("$surface.input");
            let raised = paint("$surface.raised");
            let high_contrast = theme == "high-contrast";
            match theme {
                "light" => assert!(
                    luminance(paint("$surface.base")) < luminance(raised),
                    "{registry}: light panel must stand above the canvas"
                ),
                "dark" => assert!(
                    luminance(input) < luminance(raised),
                    "{registry}: dark inputs must be recessed"
                ),
                _ => {}
            }
            check(
                "$border.default",
                input,
                "$surface.input",
                if high_contrast {
                    3.0
                } else if registry == "app" {
                    1.15
                } else {
                    1.35
                },
            );
            if registry == "app" && !high_contrast {
                for surface in [
                    "$surface.base",
                    "$surface.raised",
                    "$surface.input",
                    "$surface.overlay",
                ] {
                    for border in ["$border.default", "$border.subtle"] {
                        let ratio = contrast_over(paint(border), paint(surface));
                        assert!(
                            ratio > 1.15 && ratio < 1.75,
                            "{theme}: {border} over {surface}: {ratio:.2}"
                        );
                    }
                }
                if theme == "dark" {
                    let limit = luminance(Color::from_srgb8(47, 47, 47, 255));
                    let lip = composite_over(paint("$rim.highlight"), paint("$surface.overlay"));
                    assert!(luminance(lip) <= limit);
                }
            }
            for surface in ["$surface.input", "$surface.raised", "$surface.overlay"] {
                let ground = paint(surface);
                for affordance in ["$border.strong", "$border.focus"] {
                    check(affordance, ground, surface, 3.0);
                }
                if high_contrast {
                    check("$border.default", ground, surface, 3.0);
                }
                for ink in ["$text.primary", "$text.secondary", "$text.muted"] {
                    check(ink, ground, surface, if high_contrast { 7.0 } else { 4.5 });
                }
                if registry == "app" && high_contrast {
                    check("$text.disabled", ground, surface, 7.0);
                }
            }
            for surface in [
                "$surface.base",
                "$surface.raised",
                "$surface.elevated",
                "$surface.overlay",
                "$accent.subtle",
            ] {
                let ground = paint(surface);
                for ink in ["$text.primary", "$text.secondary"] {
                    check(ink, ground, surface, if high_contrast { 7.0 } else { 4.5 });
                }
            }
            for surface in [
                "$surface.base",
                "$surface.raised",
                "$surface.elevated",
                "$surface.overlay",
                "$surface.input",
            ] {
                let ground = paint(surface);
                for (ink, tint) in [
                    ("$status.info", "$status.info-tint"),
                    ("$status.success", "$status.success-tint"),
                    ("$status.warning", "$status.warning-tint"),
                    ("$status.danger", "$status.danger-tint"),
                ] {
                    let tinted = composite_over(paint(tint), ground);
                    let background = format!("{tint} on {surface}");
                    check(ink, tinted, &background, 4.5);
                    if registry == "app" {
                        for content in ["$text.primary", "$text.secondary"] {
                            check(content, tinted, &background, 4.5);
                        }
                    }
                }
            }
            check(
                "$text.disabled",
                paint("$surface.elevated"),
                "$surface.elevated",
                if registry == "studio" {
                    if high_contrast { 5.0 } else { 2.3 }
                } else {
                    3.0
                },
            );
            if registry == "app" {
                for status in ["info", "success", "warning", "danger"] {
                    let solid = format!("$status.{status}-solid");
                    let on_solid = format!("$status.{status}-on-solid");
                    check(
                        &on_solid,
                        paint(&solid),
                        &solid,
                        if high_contrast { 7.0 } else { 4.5 },
                    );
                }
                for selection in [
                    "$accent.selection",
                    "$accent.selection-hover",
                    "$accent.selection-active",
                ] {
                    check(
                        "$text.on-selection",
                        paint(selection),
                        selection,
                        if high_contrast { 7.0 } else { 4.5 },
                    );
                }
                check(
                    "$accent.selection",
                    paint("$surface.raised"),
                    "$surface.raised",
                    3.0,
                );
                check(
                    "$text.primary",
                    paint("$accent.selection-subtle"),
                    "$accent.selection-subtle",
                    if high_contrast { 7.0 } else { 4.5 },
                );
            }
            if registry == "studio" {
                check(
                    "$text.primary",
                    paint("$surface.selected-secondary"),
                    "$surface.selected-secondary",
                    if high_contrast { 7.0 } else { 4.5 },
                );
                let input = paint("$surface.input");
                for axis in ["x", "y", "z", "w"] {
                    let token = format!("$axis.{axis}.fill");
                    let blended = composite_over(paint(&token), input);
                    check(
                        "$text.primary",
                        blended,
                        &format!("{token} on $surface.input"),
                        if high_contrast { 7.0 } else { 4.5 },
                    );
                }
            }
            for accent in ["$accent.primary", "$accent.hover", "$accent.active"] {
                check(
                    "$text.on-accent",
                    paint(accent),
                    accent,
                    if high_contrast { 7.0 } else { 4.5 },
                );
            }
        }
    }
}

#[test]
fn studio_high_contrast_keeps_number_text_legible_over_full_fills() {
    let mut store = DataStore::new();
    let value = store.path("value");
    assert!(store.set(value, 100.into()));
    let mut tester = mount_registry_fixture(
        "studio",
        "Fixture",
        r#"@fret(1)

import "@fret_ui/studio/themes/high_contrast.fret"

import { ScrubNumber } from "@fret_ui/studio/components/scrub_number.fret"

import "@fret_ui/studio/components/property_row.fret"

extern value: Number?

export component Fixture() {
    col(gap: 8px) {
        ScrubNumber(label: "", value <=> value, min: 0, max: 100)
        drag_number &inspector(value <=> value, min: 0, max: 100, focusable: false) {
            row &inspector_frame(key: "inspector_frame", w: 100%) as part frame {
                frame &inspector_fill(key: "inspector_fill") as part fill
                text &inspector_input(key: "inspector_input") as part input
            }
        }
    }
}
"#
        .to_owned(),
        (220.0, 100.0),
        store,
    );
    tester.pump(Duration::ZERO).unwrap();
    let bounds = |name| tester.tree.visual_bounds(keyed(&tester, name)).unwrap();
    for (frame, fill, input) in [
        ("frame", "fill", "input"),
        ("inspector_frame", "inspector_fill", "inspector_input"),
    ] {
        let fill_bounds = bounds(fill);
        let input_bounds = bounds(input);
        assert!(
            fill_bounds.width >= input_bounds.width,
            "{input} is not fully filled"
        );
        let background = visual_qa::quad(&tester, bounds(frame)).0;
        let painted_fill = visual_qa::quad(&tester, fill_bounds).0;
        let (ink, _) = visual_qa::text_glyphs(&tester)
            .find(|(_, glyph)| input_bounds.contains(glyph.x, glyph.y))
            .expect("visible number");
        assert_eq!(ink, Color::WHITE);
        assert_eq!(painted_fill, token(&tester, "$scrub.fill"));
        let painted_background = composite_over(painted_fill, background);
        let contrast = contrast_over(ink, painted_background);
        assert!(contrast >= 7.0, "{input}: {contrast:.2}:1 at full fill");
    }
}

#[test]
fn app_high_contrast_separates_slider_fill_track_and_card() {
    let mut store = DataStore::new();
    let value = store.path("value");
    assert!(store.set(value, 50.into()));
    let mut tester = mount_registry_fixture(
        "app",
        "Fixture",
        r#"@fret(1)

import { high_contrast } from "@fret_ui/app/themes/high_contrast.fret"

import { Card } from "@fret_ui/app/components/card.fret"

import { Slider } from "@fret_ui/app/components/slider.fret"

extern value: Number

export component Fixture() {
    Card(w: 240px) {
        Slider(value <=> value)
    }
}
"#
        .to_owned(),
        (240.0, 100.0),
        store,
    );
    tester.pump(Duration::ZERO).unwrap();
    let bounds = |name| tester.tree.visual_bounds(keyed(&tester, name)).unwrap();
    let track = bounds("slider_track");
    let fill = bounds("slider_fill");
    assert!(fill.width > 0.0 && fill.width < track.width);
    let card = visual_qa::quad(&tester, bounds("card")).0;
    let painted_track = visual_qa::quad(&tester, track).0;
    let (painted_fill, _, fill_paint) = visual_qa::quad(&tester, fill);
    assert_eq!(painted_fill, Color::WHITE);
    let track_contrast = contrast_over(painted_track, card);
    assert!(
        track_contrast >= 7.0,
        "track over card: {track_contrast:.2}:1"
    );
    let decoration = tester
        .draw_list()
        .decoration(fill_paint.unwrap().decoration.unwrap())
        .unwrap();
    let [edge] = decoration.shadows else {
        panic!("expected one stroke separating the filled and unfilled track");
    };
    assert!(edge.inset && edge.spread == 1.0 && edge.blur == 0.0);
    for background in [painted_fill, composite_over(painted_track, card)] {
        let edge_contrast = contrast_over(edge.color, background);
        assert!(
            edge_contrast >= 3.0,
            "track separator: {edge_contrast:.2}:1"
        );
    }
}

#[test]
fn official_checkbox_and_switch_parts_follow_the_shared_value() {
    use fret_core::semantics::SemanticsFlags;

    let mut pack = RegistryFixture::read("app");
    pack.replace(
        "winner.fret",
        r#"@fret(1)

import { Checkbox, Switch, light } from "@fret_ui/app/index.fret"

extern winner: Bool?

export component Fixture() {
    col(w: 240px, h: 200px) {
        Checkbox &check(checked <=> winner)
        Switch &sw(checked: winner ?? false)
    }
}
"#
        .into(),
    );
    let mut store = DataStore::new();
    let b = store.path("winner");
    assert!(store.set(b, UiValue::Bool(true)));
    let source = pack.load("winner.fret");
    let mut tester = FretTester::mount_with_options(
        source,
        "Fixture",
        (240., 200.),
        &tags(),
        store,
        MountOptions {
            track_changes: true,
            ..Default::default()
        },
    )
    .unwrap();
    tester.pump(Duration::ZERO).unwrap();
    let checkbox = keyed(&tester, "checkbox");
    let switch = keyed(&tester, "switch");
    let switch_control = keyed(&tester, "switch_control");
    let indicator = keyed(&tester, "checkbox_mark");
    let thumb = keyed(&tester, "switch_thumb");
    let rest_x = tester.tree.bounds(thumb).unwrap().x;
    let checked_x = tester.tree.visual_bounds(thumb).unwrap().x;
    assert!(checked_x > rest_x);
    assert_eq!(
        tester.tree.style(indicator).unwrap().background,
        token(&tester, "$accent.selection")
    );
    assert_eq!(
        tester.tree.style(thumb).unwrap().background,
        token(&tester, "$text.on-selection")
    );
    assert!(tester.tree.kind(keyed(&tester, "checkbox_glyph")).is_some());
    for control in [checkbox, switch] {
        assert!(
            tester
                .tree
                .semantic_flags(control)
                .contains(SemanticsFlags::CHECKED)
        );
        assert_eq!(
            tester
                .mounted()
                .unwrap()
                .write_binding(tester.tree.parent(control).unwrap(), "value")
                .unwrap()
                .path,
            b
        );
    }

    tester.click(&Finder::Key("switch"), true).unwrap();
    accept_write(
        &mut tester,
        switch_control,
        b,
        false,
        ExpectedWrite::Base(true.into()),
        (ChangeSource::Mouse, ChangeReason::TriggerToggle),
    );
    tester.pump(Duration::from_millis(60)).unwrap();
    assert!(
        Finder::Key("checkbox_glyph")
            .find(&tester.snapshot())
            .is_empty()
    );
    let in_flight = tester.tree.visual_bounds(thumb).unwrap().x;
    assert!(in_flight > rest_x && in_flight < checked_x);
    tester.tree.set_reduced_motion(true);
    assert_eq!(tester.tree.visual_bounds(thumb).unwrap().x, rest_x);
    assert_ne!(
        tester.tree.style(indicator).unwrap().background,
        token(&tester, "$accent.primary")
    );
    assert_eq!(
        tester.tree.style(thumb).unwrap().background,
        token(&tester, "$text.muted")
    );
    for control in [checkbox, switch] {
        assert!(
            !tester
                .tree
                .semantic_flags(control)
                .contains(SemanticsFlags::CHECKED)
        );
    }
}

#[test]
fn official_command_palette_executes_against_the_outliner_before_it_opened() {
    use fret_core::{
        ChangeSource, CommandContext, CommandDescriptor, KeyChord, NodeKind, SeatId,
        semantics::SemanticsFlags,
    };

    let source = package_fixtures::fixture(
        r#"@fret(1)

import "@fret_ui/stories/app/_command_palette.fret" as app

import "@fret_ui/studio/gallery.fret" as studio

export import "@fret_ui/studio/components/tree_outliner.fret" as outline_rows

import "@fret_ui/app/themes/light.fret" as app_theme

import "@fret_ui/studio/themes/light.fret" as studio_theme

export component Fixture() {
    row(w: 100%, h: 100%) {
        studio::Gallery &workspace()
        app::GalleryCommandPalette &palette()
    }
}
"#,
    );
    let mut store = gallery_data();
    let open = store.path("showcase.palette_open");
    assert!(store.set(open, UiValue::Bool(false)));
    set_list(&mut store, "showcase.palette_results", []);
    let open_palette = store.action_interner_mut().intern("showcase.palette.open");
    let rename = store
        .action_interner_mut()
        .intern("fret-ui-studio.outliner.rename");
    let mut ui = FretTester::mount_with_options(
        source,
        "Fixture",
        (888., 648.),
        &tags(),
        store,
        MountOptions {
            track_changes: true,
            ..Default::default()
        },
    )
    .unwrap();
    attach_outliner(&mut ui);
    ui.tree
        .commands_mut()
        .register(CommandDescriptor::new(open_palette, "Open command palette"));
    ui.tree.commands_mut().register(
        CommandDescriptor::new(rename, "Rename")
            .with_argument_resolver(|_, context| context.entity().cloned())
            .with_enablement(|_, context, args| {
                context.tags().iter().any(|tag| tag.0 == "Outliner")
                    && args.and_then(UiValue::as_str) == Some("camera")
            }),
    );
    ui.pump(Duration::ZERO).unwrap();
    let root = ui.root();
    let row = outliner(&ui).row_node("camera").unwrap();
    let clear = keyed(&ui, "clear");
    let panel = ui.tree.find_by_key(root, "command_palette_panel").unwrap();
    ui.tree.set_command_entity(row, Some(text("camera")));

    let open_from = |ui: &mut FretTester, seat, focus| {
        assert!(ui.tree.set_focus_for_seat(root, seat, focus));
        let original = ui.tree.capture_command_context(root, seat, None).unwrap();
        assert!(
            ui.tree
                .execute_command(open_palette, &original, None, ChangeSource::Gamepad)
        );
        let actions = ui.take_output().actions;
        let [
            UiAction::Trigger {
                action,
                command_context: Some(captured),
                ..
            },
        ] = actions.as_slice()
        else {
            panic!("expected the registered open action")
        };
        assert_eq!(*action, open_palette);
        assert_eq!(**captured, original);
        assert!(
            ui.tree
                .set_next_layer_command_context(panel, Arc::clone(captured))
        );
        assert!(ui.store.set(open, UiValue::Bool(true)));
        ui.pump(Duration::ZERO).unwrap();
        captured.clone()
    };
    let render_result = |ui: &mut FretTester, context: &CommandContext, expected_shortcut| {
        let command = ui.tree.commands().get(rename).unwrap();
        let opening = ui
            .tree
            .layer_command_context(panel, context.seat())
            .unwrap();
        let shortcut = ui
            .tree
            .effective_command_shortcut(rename, context)
            .map(|chord| chord.label(ui.tree.shortcut_platform()))
            .unwrap_or_default();
        let disabled = ui
            .tree
            .evaluate_overlay_command(panel, rename, opening, None)
            != fret_core::CommandAvailability::Enabled;
        let result = record([
            ("id", UiValue::I64(i64::from(command.action.0))),
            ("label", text(&command.label)),
            ("shortcut", text(&shortcut)),
            ("disabled", UiValue::Bool(disabled)),
        ]);
        set_list(&mut ui.store, "showcase.palette_results", [result]);
        ui.pump(Duration::ZERO).unwrap();
        let key = keyed(ui, "showcase_palette_shortcut");
        assert!(
            matches!(ui.tree.text_content(key), Some(fret_core::text::TextContent::Plain(label)) if label == expected_shortcut)
        );
        keyed(ui, "showcase_palette_result")
    };

    let log = open_from(&mut ui, SeatId::PRIMARY, clear);
    assert!(log.tags().iter().any(|tag| tag.0 == "LogConsole"));
    let disabled = render_result(&mut ui, &log, "");
    assert!(
        ui.tree
            .semantic_flags(disabled)
            .contains(SemanticsFlags::DISABLED)
    );
    ui.click(&Finder::Key("showcase_palette_result"), false)
        .unwrap();
    assert!(ui.take_output().actions.is_empty());
    assert!(ui.store.set(open, UiValue::Bool(false)));
    ui.pump(Duration::ZERO).unwrap();

    let seat = SeatId(7);
    let captured = open_from(&mut ui, seat, row);
    assert_eq!(captured.seat(), seat);
    assert_eq!(captured.surface(), root);
    assert_eq!(captured.focus(), Some(row));
    assert_eq!(captured.entity(), Some(&text("camera")));
    let pick = render_result(&mut ui, &captured, "F2");
    assert!(
        !ui.tree
            .semantic_flags(pick)
            .contains(SemanticsFlags::DISABLED)
    );
    let search = keyed(&ui, "command_palette_search");
    assert_eq!(ui.tree.focused_for_seat(seat), Some(search));
    assert!(ui.tree.commands_mut().remap(
        rename,
        Some(KeyChord::single(KeyStroke::logical(
            KeyCode::Function(4),
            Default::default()
        )))
    ));
    assert_eq!(render_result(&mut ui, &captured, "F4"), pick);
    ui.click(&Finder::Key("showcase_palette_result"), true)
        .unwrap();
    let output = ui.take_output();
    assert_trigger(&ui, &output.actions, pick, "showcase.palette.pick");
    let [
        UiAction::Trigger {
            payload: Some(UiValue::I64(id)),
            command_context: Some(opening),
            ..
        },
    ] = output.actions.as_slice()
    else {
        panic!("expected a palette pick with its opening context");
    };
    assert_eq!(*id, i64::from(rename.0));
    assert_eq!(opening.seat(), seat);
    assert!(
        ui.tree
            .execute_overlay_command(panel, rename, opening, None, ChangeSource::Mouse)
    );
    assert_eq!(ui.tree.focused_for_seat(seat), Some(row));
    assert!(
        matches!(ui.take_output().actions.as_slice(), [UiAction::Trigger { source, action, payload: Some(entity), seat: origin, surface, command_context: Some(context), .. }]
        if (*source, *action, *origin) == (row, rename, seat)
            && *surface == ui.tree.surface_origin(root)
            && entity.as_str() == Some("camera")
            && *context == captured)
    );
}

#[test]
fn app_form_publishes_edits_and_accessible_names_without_host_glue() {
    let mut pack = RegistryFixture::read("app");
    let source = revision(&mut pack, "light", APP_SIZE, "@fret_ui/app/", false);
    let manifest = source
        .clone()
        .compile(&tags())
        .unwrap()
        .manifest("Fixture")
        .unwrap();
    for name in ["stop", "option", "value"] {
        assert!(
            !manifest.read_paths.iter().any(|entry| entry.name == name),
            "leaked {name}"
        );
    }
    let mut tester = mount_gallery(source, APP_SIZE, false);
    check_pointer_cue(
        &mut tester,
        "Apply settings",
        "gallery.apply",
        "@fret_ui/app/cues/click",
    );
    let [publish] = Finder::Label("Publish preview")
        .and(Finder::Role(SemanticsRole::Button))
        .find(&tester.snapshot())
        .try_into()
        .unwrap();
    let fill = tester.tree.style(publish).unwrap().background;
    let [caption] = tester.tree.children(publish) else {
        panic!("missing disabled caption")
    };
    let ink = tester.tree.style(*caption).unwrap().text_color;
    assert!(contrast_over(ink, fill) >= 3.0);
    let secondary = token(&tester, "$text.secondary");
    let disabled = token(&tester, "$text.disabled");
    assert!(
        luminance(ink) > luminance(secondary) && luminance(ink) < luminance(disabled),
        "caption {ink:?}, secondary {secondary:?}, disabled {disabled:?}"
    );
    let root = tester.root();
    assert!(!tester.tree.activate_semantic(root, publish));

    let field = Finder::Key("workspace_name").and(Finder::Role(SemanticsRole::TextInput));
    tester.click(&field, true).unwrap();
    let path = mounted_path(&tester, "project_name");
    let input = tester.tree.focused().unwrap();
    let semantic = tester.tree.semantic_node(input).unwrap();
    let label = semantic.labelled_by.expect("declarative Field label");
    assert_eq!(
        tester.tree.semantic_node(label).unwrap().label.as_deref(),
        Some("Project name")
    );
    assert!(semantic.described_by.is_some());
    tester.dispatch(InputEvent::TextCommit("X".into()));
    let output = tester.take_output();
    assert!(
        output.actions.is_empty(),
        "mounted local state settles without host actions: {:?}",
        output.actions
    );
    assert!(output.cues.is_empty());
    assert!(
        tester
            .store
            .get(path)
            .and_then(UiValue::as_str)
            .is_some_and(|text| text.contains('X'))
    );
    tester.pump(Duration::ZERO).unwrap();

    let samples = mounted_path(&tester, "samples");
    assert_eq!(
        tester.store.get(samples).and_then(UiValue::as_f64),
        Some(8.0)
    );
    let number = Finder::Key("number_input").and(Finder::Role(SemanticsRole::SpinButton));
    let [number_node] = number.find(&tester.snapshot()).try_into().unwrap();
    let number_control = std::iter::successors(tester.tree.parent(number_node), |&node| {
        tester.tree.parent(node)
    })
    .find_map(|node| {
        let state = tester.base.state(tester.base.control(node)?)?;
        (state.spec().tag == "drag_number").then_some(state)
    })
    .expect("NumberField drag_number controller");
    assert_eq!(
        tester
            .tree
            .semantic_node(number_node)
            .unwrap()
            .numeric
            .map(|value| value.value),
        Some(8.0),
        "NumberField accepted {:?}, port {:?}, input {:?}, samples {samples:?}",
        number_control.accepted_value(),
        number_control.port(),
        number_control.part(fret_base::PartId("input")),
    );
    tester
        .click(&Finder::Label("Increase value"), true)
        .unwrap();
    let step = tester.take_output();
    tester.pump(Duration::ZERO).unwrap();
    assert_eq!(
        tester.store.get(samples).and_then(UiValue::as_f64),
        Some(9.0),
        "number step output: {step:?}"
    );
    tester.click(&number, true).unwrap();
    let len = tester
        .tree
        .text_edit(number_node)
        .unwrap()
        .draft()
        .encode_utf16()
        .count();
    assert!(tester.tree.set_text_selection_utf16(number_node, [0, len]));
    assert!(
        tester
            .dispatch(InputEvent::TextCommit("bad".into()))
            .consumed
    );
    tester.pump(Duration::ZERO).unwrap();
    assert!(
        tester
            .tree
            .pseudo_state(number_node)
            .contains(PseudoState::INVALID)
    );
    assert_eq!(
        tester.store.get(samples).and_then(UiValue::as_f64),
        Some(9.0)
    );
    key(&mut tester, KeyCode::Escape);

    let quality = mounted_path(&tester, "quality");
    tester.click(&Finder::Key("select_trigger"), true).unwrap();
    tester.pump(Duration::ZERO).unwrap();
    tester
        .click(
            &Finder::Label("High").and(Finder::Role(SemanticsRole::Option)),
            true,
        )
        .unwrap();
    tester.pump_until_settled().unwrap();
    assert_eq!(tester.store.get(quality), Some(&text("High")));
    assert!(
        !tester
            .tree
            .surface_layers(tester.root())
            .any(|layer| layer.kind == LayerKind::Menu)
    );
    check_a11y_invariants(&tester.snapshot()).unwrap();
}

#[test]
fn app_form_projects_affixes_into_one_frame_and_links_the_control() {
    let mut pack = RegistryFixture::read("app");
    pack.replace(
        "affixes.fret",
        r#"@fret(1)

import { Input, NumberField } from "@fret_ui/app/components/field.fret"

export component Fixture() {
    state name: String = "example"
    state count: Number? = 5.0
    state error: String = ""
    col(w: 320px) {
        Input &address(label: "Address", value <=> name, error: error) {
            fill prefix {
                text &protocol("https://", key: "protocol")
            }
            fill suffix {
                text &domain(".test", key: "domain")
            }
        }
        NumberField &quantity(label: "Quantity", value <=> count, description: "Units to order", min: 1, max: 10)
    }
}
"#
        .into(),
    );
    let mut tester = mount_gallery(pack.load("affixes.fret"), [320, 220], false);
    let editor = keyed(&tester, "input");
    let number = keyed(&tester, "number_input");
    let frame = tester.tree.parent(editor).unwrap();
    let mount = tester.mounted().unwrap();
    assert_eq!(mount.part(frame), Some("frame"));
    assert_eq!(
        tester.tree.parent(number),
        Some(keyed(&tester, "number_frame"))
    );
    assert_eq!(
        tester.tree.children(frame),
        &[keyed(&tester, "protocol"), editor, keyed(&tester, "domain")]
    );
    for (node, expected) in [(editor, "Address"), (number, "Quantity")] {
        let label = tester
            .tree
            .semantic_node(node)
            .unwrap()
            .labelled_by
            .unwrap();
        assert_eq!(
            tester.tree.semantic_node(label).unwrap().label.as_deref(),
            Some(expected)
        );
    }
    assert!(
        tester
            .tree
            .semantic_node(number)
            .unwrap()
            .described_by
            .is_some()
    );
    assert!(
        tester
            .tree
            .semantic_node(editor)
            .unwrap()
            .described_by
            .is_none()
    );
    let error = mounted_path(&tester, "error");
    assert!(tester.store.set(error, text("Host name is missing")));
    tester.click(&Finder::Key("input"), true).unwrap();
    tester.pump(Duration::ZERO).unwrap();
    let semantic = tester.tree.semantic_node(editor).unwrap();
    let hint = tester
        .tree
        .semantic_node(semantic.described_by.unwrap())
        .unwrap();
    assert_eq!(hint.label.as_deref(), Some("Host name is missing"));
    assert!(
        tester
            .tree
            .pseudo_state(editor)
            .contains(PseudoState::INVALID)
    );
    let style = tester.tree.style(frame).unwrap();
    assert_eq!(style.border_color, token(&tester, "$status.danger"));
    let decoration = style.decoration.unwrap();
    assert_eq!(decoration.ring_width, 3.0);
    assert_eq!(decoration.ring_offset, 0.0);
    assert!(decoration.shadows.is_empty());
    check_a11y_invariants(&tester.snapshot()).unwrap();
}

#[test]
fn studio_scrub_routes_edits_through_the_real_numeric_control() {
    let mut pack = RegistryFixture::read("studio");
    let source = revision(&mut pack, "light", STUDIO_SIZE, "@fret_ui/studio/", false);
    let mut tester = mount_gallery(source, STUDIO_SIZE, false);
    let finder = Finder::Role(SemanticsRole::SpinButton).and(Finder::Label("Exposure"));
    let [field] = finder.find(&tester.snapshot()).try_into().unwrap();
    tester.click(&finder, true).unwrap();
    assert_eq!(tester.tree.focused(), Some(field));
    assert_eq!(
        tester.tree.active_input_device(),
        fret_core::ActiveInputDevice::Mouse
    );
    assert!(tester.tree.is_text_editing(field));
    assert!(
        tester
            .tree
            .pseudo_state(field)
            .contains(PseudoState::FOCUS_VISIBLE),
        "Exposure is a text editor and keeps focus visible during pointer editing"
    );
    let len = tester
        .tree
        .text_edit(field)
        .unwrap()
        .draft()
        .encode_utf16()
        .count();
    assert!(tester.tree.set_text_selection_utf16(field, [0, len]));
    assert!(tester.dispatch(InputEvent::TextCommit("7".into())).consumed);
    key(&mut tester, KeyCode::Enter);
    let exposure = mounted_path(&tester, "studio_exposure");
    tester.pump(Duration::ZERO).unwrap();
    assert_eq!(
        tester.store.get(exposure).and_then(UiValue::as_f64),
        Some(7.0)
    );
    assert!(tester.take_output().actions.is_empty());
    check_a11y_invariants(&tester.snapshot()).unwrap();
}

#[test]
fn studio_label_divider_drags_from_hit_slop_and_resizes_every_property() {
    let mut pack = RegistryFixture::read("studio");
    let source = revision(&mut pack, "light", STUDIO_SIZE, "@fret_ui/studio/", false);
    let mut tester = mount_gallery(source, STUDIO_SIZE, false);
    let divider = keyed(&tester, "label_divider");
    let columns = Finder::Key("label-column").find(&tester.snapshot());
    assert!(columns.len() >= 5);
    let widths = |tester: &FretTester| {
        columns
            .iter()
            .map(|&id| tester.tree.bounds(id).unwrap().width)
            .collect::<Vec<_>>()
    };
    let before = widths(&tester);
    let bounds = tester.tree.bounds(divider).unwrap();
    assert_eq!(bounds.width, 1.0);
    let point = [bounds.x + 2.5, bounds.y + bounds.height * 0.5];
    assert_eq!(tester.tree.hit_test(tester.root(), point), Some(divider));
    assert_ne!(
        tester
            .tree
            .hit_test(tester.root(), [bounds.x + 4.0, point[1]]),
        Some(divider)
    );
    let drag = |phase: PointerPhase, point| phase.at(PointerId::Mouse, point);
    tester.dispatch(drag(PointerPhase::Move([0.0; 2]), point));
    assert_eq!(
        tester
            .dispatch(drag(PointerPhase::Down(PointerButton::Primary), point))
            .target,
        Some(divider)
    );
    let end = [point[0] + 28.0, point[1]];
    tester.dispatch(drag(PointerPhase::Move([28.0, 0.0]), end));
    tester.dispatch(drag(PointerPhase::Up(PointerButton::Primary), end));
    tester.pump(Duration::ZERO).unwrap();
    let after = widths(&tester);
    let fraction = mounted_path(&tester, "inspector_label_fraction");
    assert!(
        tester
            .store
            .get(fraction)
            .and_then(UiValue::as_f64)
            .unwrap()
            > 0.29
    );
    for (&new, old) in after.iter().zip(before) {
        assert!(new > old + 10.0);
        assert!((new - after[0]).abs() <= 1.0);
    }
}

#[test]
fn app_grid_keeps_its_viewport_when_switching_to_matrix_bands() {
    let mut pack = RegistryFixture::read("app");
    pack.replace(
        "matrix.fret",
        r#"@fret(1)

import { light } from "@fret_ui/app/themes/light.fret"

import { DataGrid } from "@fret_ui/app/components/data_grid.fret"

extern readonly rows: List<Number>?
extern readonly columns: List<Number>?

export component Main() {
    DataGrid(viewport_height: 40, row_heights: rows, column_widths: columns)
}
"#
        .into(),
    );
    let mut tester = FretTester::mount_with_options(
        pack.load("matrix.fret"),
        "Main",
        (120.0, 48.0),
        &[DATA_GRID_TAG],
        DataStore::new(),
        MountOptions {
            track_changes: true,
            ..Default::default()
        },
    )
    .unwrap();
    tester.pump(Duration::ZERO).unwrap();
    let mut grids = GridMounts::default();
    tester
        .sync_mount(|tree, store, mount, delta| {
            assert!(
                grids
                    .apply_delta(tree, store, Some(mount), &delta, |_, _| {})
                    .is_empty()
            );
        })
        .unwrap();
    let viewport = keyed(&tester, "data_grid_viewport");
    assert!(grids.get(viewport).is_some());
    set_list(&mut tester.store, "rows", [12, 18].map(UiValue::I64));
    set_list(&mut tester.store, "columns", [24, 32, 40].map(UiValue::I64));
    tester.pump(Duration::ZERO).unwrap();
    tester
        .sync_mount(|tree, store, mount, delta| {
            assert!(delta.removed.is_empty() && delta.spawned.is_empty());
            assert!(
                grids
                    .apply_delta(tree, store, Some(mount), &delta, |_, _| {})
                    .is_empty()
            );
        })
        .unwrap();
    assert_eq!(keyed(&tester, "data_grid_viewport"), viewport);
    let grid = grids.get_mut(viewport).unwrap();
    assert_eq!(grid.content_size(), [96.0, 30.0]);
    grid.set_viewport([120.0, 40.0]).unwrap();
    grid.insert_cell(
        Cell::new(1, 2),
        GridItem {
            key: "preview".into(),
            value: text("Preview"),
        },
    )
    .unwrap();
    let plan = grid
        .sync_nodes(&mut tester.tree, viewport, &[], |_, _| {})
        .unwrap();
    assert_eq!(plan.tiles.len(), 6);
    let cell = grid.node(&GridSlot::Item("preview".into())).unwrap();
    let row = tester.tree.parent(cell).unwrap();
    assert_eq!(
        tester.tree.semantic_node(row).map(|node| node.role),
        Some(fret_core::semantics::SemanticsRole::Row)
    );
    assert_eq!(tester.tree.parent(row), Some(viewport));
}

#[test]
fn app_select_scrolls_records_and_skips_disabled_options() {
    use fret_core::{NavDirection, semantics::SemanticsFlags};

    let mut pack = RegistryFixture::read("app");
    pack.replace(
        "select_fixture.fret",
        r#"@fret(1)

import { Select, ChoiceItem } from "@fret_ui/app/components/select.fret"

extern chosen: RowKey?

extern readonly presets: List<ChoiceItem>

export component Fixture() {
    col(w: 200px) {
        Select(label: "Preset", options: presets, value <=> chosen, max_popup_height: 112)
    }
}
"#
        .into(),
    );
    let mut store = DataStore::new();
    let chosen = store.path("chosen");
    assert!(store.set(chosen, text("p0")));
    set_list(
        &mut store,
        "presets",
        (0..20).map(|index| {
            record([
                ("id", text(&format!("p{index}"))),
                ("label", text(&format!("Preset {index}"))),
                ("disabled", (index == 1).into()),
            ])
        }),
    );
    let mut ui = FretTester::mount_with_options(
        pack.load("select_fixture.fret"),
        "Fixture",
        (260.0, 220.0),
        &tags(),
        store,
        MountOptions {
            track_changes: true,
            ..Default::default()
        },
    )
    .unwrap();
    ui.pump(Duration::ZERO).unwrap();
    let trigger = keyed(&ui, "select_trigger");
    ui.click(&Finder::Key("select_trigger"), true).unwrap();
    ui.pump(Duration::from_millis(120)).unwrap();
    let popup = keyed(&ui, "select_options");
    let viewport = keyed(&ui, "scroll_area_viewport");
    assert!(ui.tree.scroll_limit(viewport)[1] > 0.0);
    let rect = ui.tree.layer_placement(popup).unwrap().bounds;
    assert_eq!(rect.width, ui.tree.bounds(trigger).unwrap().width);
    let snapshot = ui.snapshot();
    let [first] = Finder::Label("Preset 0")
        .and(Finder::Role(SemanticsRole::Option))
        .find(&snapshot)
        .try_into()
        .unwrap();
    let [disabled] = Finder::Label("Preset 1")
        .and(Finder::Role(SemanticsRole::Option))
        .find(&snapshot)
        .try_into()
        .unwrap();
    let [next] = Finder::Label("Preset 2")
        .and(Finder::Role(SemanticsRole::Option))
        .find(&snapshot)
        .try_into()
        .unwrap();
    assert_eq!(ui.tree.focused(), Some(trigger));
    assert_eq!(
        ui.tree.semantic_node(trigger).unwrap().active_descendant,
        Some(first)
    );
    assert!(
        ui.tree
            .semantic_flags(disabled)
            .contains(SemanticsFlags::DISABLED)
    );
    let trigger_text = keyed(&ui, "select_value");
    let option_text = ui.tree.children(first)[0];
    let (x, option_x) = (
        ui.tree.bounds(trigger_text).unwrap().x,
        ui.tree.bounds(option_text).unwrap().x,
    );
    assert!((x - option_x).abs() <= 1.0, "{x} vs {option_x}");
    key(&mut ui, KeyCode::Arrow(NavDirection::Down));
    assert_eq!(
        ui.tree.semantic_node(trigger).unwrap().active_descendant,
        Some(next)
    );
    key(&mut ui, KeyCode::Enter);
    let control = keyed(&ui, "select");
    accept_write(
        &mut ui,
        control,
        chosen,
        "p2",
        ExpectedWrite::Base("p0".into()),
        (ChangeSource::Keyboard, ChangeReason::StepKey),
    );
    assert!(!ui.tree.pseudo_state(trigger).contains(PseudoState::OPEN));
}

#[test]
fn named_and_namespaced_registry_imports_render_identically() {
    for (kind, size, theme) in [("app", APP_SIZE, "light"), ("studio", STUDIO_SIZE, "dark")] {
        let mut pack = RegistryFixture::read(kind);
        let prefix = format!("@fret_ui/{kind}/");
        let named = mount_gallery(
            revision(&mut pack, theme, size, &prefix, false),
            size,
            false,
        );
        let namespaced =
            mount_gallery(revision(&mut pack, theme, size, &prefix, true), size, false);
        assert_eq!(
            named.draw_list().fingerprint(),
            namespaced.draw_list().fingerprint(),
            "{kind}"
        );
    }
}

#[test]
fn studio_outliner_indentation_follows_the_theme_spacing() {
    let mut pack = RegistryFixture::read("studio");
    pack.replace(
        "indentation.fret",
        r#"@fret(1)

import "@fret_ui/studio/themes/dark.fret"

import { TreeOutliner } from "@fret_ui/studio/components/tree_outliner.fret"

export component Fixture() {
    TreeOutliner(label: "Scene objects", view_height: 96px)
}
"#
        .into(),
    );
    let mut tester = mount_gallery(pack.load("indentation.fret"), STUDIO_SIZE, false);
    let indent = |tester: &FretTester| {
        let [root, child] = ["scene", "camera"].map(|key| {
            let row = outliner(tester).row_node(key).unwrap();
            let label = tester.tree.find_by_key(row, "label").unwrap();
            tester.tree.visual_bounds(label).unwrap().x
        });
        child - root
    };
    assert_eq!(indent(&tester), 16.0);
    let theme = "themes/dark.fret";
    let source = std::str::from_utf8(&pack.assets[theme].0).unwrap();
    assert!(source.contains("export space.xl: Number = 12"));
    pack.replace(
        theme,
        source.replace(
            "export space.xl: Number = 12",
            "export space.xl: Number = 19",
        ),
    );
    tester.reload(pack.load("indentation.fret")).unwrap();
    tester.pump(Duration::ZERO).unwrap();
    assert_eq!(indent(&tester), 23.0);
}

#[test]
fn studio_outliner_applies_hover_styles_to_resident_rows() {
    let mut pack = RegistryFixture::read("studio");
    let mut tester = mount_gallery(
        revision(&mut pack, "dark", STUDIO_SIZE, "", false),
        STUDIO_SIZE,
        false,
    );
    let [normal, selected] =
        ["scene", "camera"].map(|key| outliner(&tester).row_node(key).unwrap());
    let motion = |tester: &mut FretTester, point| {
        tester.dispatch(PointerPhase::Move([0.0, 0.0]).at(PointerId::Mouse, point));
        let outline = tester.base.control(keyed(tester, "outline")).unwrap();
        tester
            .base
            .refresh_tree_view(&mut tester.tree, &mut tester.store, outline)
            .unwrap();
        tester.pump(Duration::ZERO).unwrap();
    };
    let cursor_at = |tester: &mut FretTester, row| {
        let bounds = tester.tree.visual_bounds(row).unwrap();
        motion(
            tester,
            [
                bounds.x + bounds.width * 0.5,
                bounds.y + bounds.height * 0.5,
            ],
        );
    };
    let fill_of = |tester: &FretTester, row| tester.tree.style(row).unwrap().background;
    let unselected_fill = fill_of(&tester, normal);
    assert_eq!(
        fill_of(&tester, selected),
        token(&tester, "$surface.selected-secondary")
    );
    assert!(tester.tree.set_accessibility_focus(tester.root(), selected));
    tester.pump(Duration::ZERO).unwrap();
    let selected_fill = token(&tester, "$accent.subtle");
    assert_eq!(fill_of(&tester, selected), selected_fill);

    cursor_at(&mut tester, normal);
    assert_eq!(
        fill_of(&tester, normal),
        token(&tester, "$surface.hover"),
        "normal row state {:?}, bounds {:?}",
        tester.tree.pseudo_state(normal),
        tester.tree.visual_bounds(normal)
    );
    cursor_at(&mut tester, selected);
    assert_eq!(fill_of(&tester, normal), unselected_fill);
    let (fill, _, paint) = visual_qa::quad(&tester, tester.tree.visual_bounds(selected).unwrap());
    assert_ne!(fill, selected_fill);
    assert_ne!(fill, token(&tester, "$surface.hover"));
    assert_eq!(paint.unwrap().border_color, token(&tester, "$accent.text"));
    let state = tester.tree.pseudo_state(selected);
    assert!(state.contains(PseudoState::SELECTED));

    motion(&mut tester, [1.0, 1.0]);
    assert_eq!(fill_of(&tester, selected), selected_fill);
}

#[test]
fn studio_tree_outliner_renames_the_active_row_inline_with_f2() {
    use fret_core::semantics::SemanticsFlags;

    let mut store = gallery_data();
    let selection = store.path("gallery.outliner_selection");
    let mut ui = mount_studio_component(
        r#"TreeOutliner(selection <=> outliner_selection) {
    on rename(value) => emit scene_rename(value)
}"#,
        store,
    );
    attach_outliner(&mut ui);
    ui.pump(Duration::ZERO).unwrap();

    let outline = keyed(&ui, "outline");
    let row = outliner(&ui).row_node("camera").unwrap();
    let label = ui.tree.find_by_key(row, "label").unwrap();
    let editor = ui.tree.find_by_key(row, "rename").unwrap();
    let row_bounds = ui.tree.bounds(row).unwrap();
    let label_bounds = ui.tree.bounds(label).unwrap();
    assert!(
        ui.tree
            .semantic_flags(editor)
            .contains(SemanticsFlags::HIDDEN)
    );
    assert!(ui.tree.set_focus_in(ui.root(), outline));
    key(&mut ui, KeyCode::Function(2));
    ui.pump(Duration::ZERO).unwrap();

    assert_eq!(ui.tree.focused(), Some(editor));
    assert!(ui.tree.is_text_editing(editor));
    assert_eq!(ui.tree.text_edit(editor).unwrap().draft(), "Camera Rig");
    let editor_bounds = ui.tree.bounds(editor).unwrap();
    assert!(editor_bounds.width > 0.0 && editor_bounds.height > 0.0);
    assert!(editor_bounds.y >= row_bounds.y);
    assert!(editor_bounds.y + editor_bounds.height <= row_bounds.y + row_bounds.height);
    assert_eq!(ui.tree.bounds(row), Some(row_bounds));
    assert_eq!(ui.tree.bounds(label), Some(label_bounds));

    assert!(
        ui.dispatch(InputEvent::TextCommit("Main camera".into()))
            .consumed
    );
    key(&mut ui, KeyCode::Enter);
    ui.pump(Duration::ZERO).unwrap();
    let actions = ui.take_output().actions;
    assert_trigger(&ui, &actions, editor, "scene.rename");
    assert!(
        matches!(actions.as_slice(), [UiAction::Trigger { payload: Some(UiValue::Object(fields)), .. }]
        if fields["key"].as_str() == Some("camera") && fields["label"].as_str() == Some("Main camera"))
    );
    assert_eq!(ui.tree.focused(), Some(outline));
    assert!(
        ui.tree
            .semantic_flags(editor)
            .contains(SemanticsFlags::HIDDEN)
    );
    assert_eq!(ui.tree.bounds(row), Some(row_bounds));
    assert_eq!(ui.tree.bounds(label), Some(label_bounds));
    assert_eq!(
        ui.store.get(selection).unwrap().as_list().unwrap(),
        &[text("camera")]
    );
}

fn mount_studio_component(body: &str, store: DataStore) -> FretTester {
    let mut pack = RegistryFixture::read("studio");
    pack.replace(
        "component.fret",
        format!(
            r#"
            @fret(1)

            import "@fret_ui/studio"
                        import {{ Icons }} from "@fret_ui/icons"
            action camera_reset() = "camera.reset"
            action camera_snap(String) = "camera.snap"
            action asset_folder(RowKey) = "asset.folder"
            action open_menu() = "menu.open"
            action close_menu() = "menu.close"
            action menu_choose(RowKey) = "menu.choose"
            action studio_command(RowKey) = "studio.command"
            action scene_rename(TreeRenameRequest) = "scene.rename"
            action position_reset(String) = "position.reset"
            action position_keyframe(String) = "position.keyframe"
            action position_copy(String) = "position.copy"
            extern readonly host_menus: List<MenuItem> = "menus"
            extern readonly commands: List<MenuOption>
            extern readonly path: List<BreadcrumbItem>
            extern readonly log: List<LogEntry> = "gallery.log"
            extern readonly entry: LogEntry?
            extern checked: Bool
            extern snap_enabled: Bool
            extern split_ratio: Number
            extern inspector_expanded: Bool = "inspector.expanded"
            extern outliner_selection: List<RowKey>? = "gallery.outliner_selection"
            extern picker_open: Bool? = "picker_open"
            extern asset_query: String? = "asset_query"
            extern results_empty: Bool = "results_empty"
            extern context_open: Bool? = "menu_open"
            extern context_point: Vec2? = "menu_point"
            extern position: Vec3
            extern position_x: Number = "position.x"

            export component Fixture() {{
                col &component_fixture(key: "component_fixture", w: 560px, h: 280px) {{
                    {body}
                }}
            }}
            "#,
        ),
    );
    let mut tester = FretTester::mount_with_options(
        pack.load("component.fret"),
        "Fixture",
        (560.0, 280.0),
        &tags(),
        store,
        MountOptions {
            track_changes: true,
            ..Default::default()
        },
    )
    .unwrap();
    tester.pump(Duration::ZERO).unwrap();
    tester
}

#[test]
fn carousel_rotation_toggle_keeps_its_label_and_pause_across_temporary_stops() {
    let mut store = DataStore::new();
    let autoplay = store.path("autoplay");
    let show_toggle = store.path("show_toggle");
    assert!(store.set(autoplay, 100.0.into()));
    assert!(store.set(show_toggle, false.into()));
    let mut ui = mount_registry_fixture(
        "app",
        "Fixture",
        r#"@fret(1)

import { AppTokens, dark } from "@fret_ui/app/core.fret"
import { Carousel } from "@fret_ui/app/components/carousel.fret"

extern readonly autoplay: Number

extern readonly show_toggle: Bool

export component Fixture() {
    state page: Int = 1
    col(w: 480px, h: 240px, bg: $AppTokens.surface.base) @theme(apply: dark) {
        Carousel(
            page <=> page,
            autoplay: autoplay,
            wrap: true,
            show_autoplay_toggle: show_toggle,
            slides: [{ id: "a", label: "First" }, { id: "b", label: "Second" }],
        )
        button(key: "outside", a11y_label: "Outside")
    }
}
"#
        .into(),
        (480.0, 240.0),
        store,
    );
    ui.dispatch(InputEvent::WindowFocus(true));
    ui.pump(Duration::ZERO).unwrap();
    let toggle = keyed(&ui, "carousel_autoplay_toggle");
    let outside = keyed(&ui, "outside");
    let carousel = ui.tree.parent(toggle).unwrap();
    let rotation = |ui: &FretTester, paused| {
        let semantics = ui.tree.semantic_node(toggle).unwrap();
        assert_eq!(semantics.role, SemanticsRole::Button);
        assert_eq!(semantics.pressed, Some(paused));
        assert_eq!(
            semantics.label.as_deref(),
            Some(if paused {
                "Start slide rotation"
            } else {
                "Pause slide rotation"
            })
        );
    };
    rotation(&ui, false);
    key(&mut ui, KeyCode::Tab);
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(ui.tree.focused(), Some(toggle));
    assert_eq!(
        ui.tree.state_attr(carousel, "data-autoplay"),
        Some("paused")
    );
    rotation(&ui, false);

    key(&mut ui, KeyCode::Enter);
    ui.pump(Duration::ZERO).unwrap();
    rotation(&ui, true);
    ui.hover(&Finder::Key("carousel_autoplay_toggle"), true)
        .unwrap();
    ui.dispatch(InputEvent::WindowFocus(false));
    ui.pump(Duration::from_millis(250)).unwrap();
    rotation(&ui, true);
    ui.dispatch(InputEvent::WindowFocus(true));
    assert!(ui.tree.set_focus_in(ui.root(), outside));
    ui.hover(&Finder::Key("outside"), true).unwrap();
    ui.pump(Duration::from_millis(250)).unwrap();
    rotation(&ui, true);
    let carousel = ui.base.control(carousel).unwrap();
    let page = |ui: &FretTester| ui.base.state(carousel).unwrap().accepted_value().as_i64();
    assert_eq!(page(&ui), Some(1));

    ui.click(&Finder::Key("carousel_autoplay_toggle"), true)
        .unwrap();
    ui.pump(Duration::ZERO).unwrap();
    rotation(&ui, false);
    assert!(ui.tree.set_focus_in(ui.root(), outside));
    ui.hover(&Finder::Key("outside"), true).unwrap();
    ui.pump(Duration::from_millis(100)).unwrap();
    assert_eq!(page(&ui), Some(2));

    assert!(ui.store.set(autoplay, 0.into()));
    ui.pump(Duration::ZERO).unwrap();
    assert!(
        Finder::Key("carousel_autoplay_toggle")
            .find(&ui.snapshot())
            .is_empty()
    );
    assert!(ui.store.set(show_toggle, true.into()));
    ui.pump(Duration::ZERO).unwrap();
    let shown = keyed(&ui, "carousel_autoplay_toggle");
    assert!(ui.tree.pseudo_state(shown).contains(PseudoState::DISABLED));
    assert_eq!(
        ui.tree.semantic_node(shown).unwrap().label.as_deref(),
        Some("Slide rotation unavailable")
    );
}

#[test]
fn pagination_jumps_to_a_page_and_clamps_after_the_page_count_changes() {
    use fret_core::{NodeKind, semantics::AriaCurrent};

    let mut store = DataStore::new();
    let count = store.path("count");
    let show_pages = store.path("show_pages");
    assert!(store.set(count, 12.into()));
    assert!(store.set(show_pages, true.into()));
    let mut ui = mount_registry_fixture(
        "app",
        "Fixture",
        r#"@fret(1)

import { AppTokens } from "@fret_ui/app/themes/light.fret"
import { Pagination } from "@fret_ui/app/components/pagination.fret"

extern readonly count: Int

extern readonly show_pages: Bool

export component Fixture() {
    state current: Int = 6
    col(w: 560px, h: 180px, bg: $AppTokens.surface.base) {
        Pagination(page <=> current, page_count: count, show_pages: show_pages)
    }
}
"#
        .into(),
        (560.0, 180.0),
        store,
    );
    ui.pump(Duration::ZERO).unwrap();
    let button = |label| Finder::Role(SemanticsRole::Button).and(Finder::Label(label));
    let assert_page = |ui: &FretTester, label, status: &str| {
        let [current] = button(label).find(&ui.snapshot()).try_into().unwrap();
        assert_eq!(
            ui.tree
                .semantic_node(current)
                .unwrap()
                .properties
                .unwrap()
                .current,
            Some(AriaCurrent::Page)
        );
        assert_eq!(
            ui.tree
                .text_content(keyed(ui, "pagination_page"))
                .map(|text| text.as_str()),
            Some(status)
        );
    };
    let ellipses = |ui: &FretTester| {
        Finder::Key("pagination_ellipsis")
            .find(&ui.snapshot())
            .len()
    };
    let assert_disabled = |ui: &FretTester, label| {
        let [arrow] = button(label).find(&ui.snapshot()).try_into().unwrap();
        assert!(ui.tree.pseudo_state(arrow).contains(PseudoState::DISABLED));
    };

    assert_page(&ui, "Page 6", "6 / 12");
    assert_eq!(ellipses(&ui), 2);
    assert!(button("Page 3").find(&ui.snapshot()).is_empty());
    ui.click(&button("Page 12"), true).unwrap();
    ui.pump(Duration::ZERO).unwrap();
    assert_page(&ui, "Page 12", "12 / 12");
    assert_eq!(ellipses(&ui), 1);
    assert_disabled(&ui, "Next");

    assert!(ui.store.set(count, 4.into()));
    ui.pump(Duration::ZERO).unwrap();
    assert_page(&ui, "Page 4", "4 / 4");
    assert_disabled(&ui, "Next");
    assert_eq!(ellipses(&ui), 0);
    ui.click(&button("Previous"), true).unwrap();
    ui.pump(Duration::ZERO).unwrap();
    assert_page(&ui, "Page 3", "3 / 4");

    assert!(ui.store.set(show_pages, false.into()));
    ui.pump(Duration::ZERO).unwrap();
    assert!(button("Page 3").find(&ui.snapshot()).is_empty());
    assert_eq!(
        ui.tree
            .text_content(keyed(&ui, "pagination_page"))
            .map(|text| text.as_str()),
        Some("3 / 4")
    );

    assert!(ui.store.set(count, 0.into()));
    ui.pump(Duration::ZERO).unwrap();
    assert_disabled(&ui, "Previous");
    assert_disabled(&ui, "Next");
    assert!(button("Page 1").find(&ui.snapshot()).is_empty());
    assert_eq!(
        ui.tree
            .text_content(keyed(&ui, "pagination_page"))
            .map(|text| text.as_str()),
        Some("0 / 0")
    );
}

#[test]
fn select_respects_close_policy_and_still_dismisses_on_escape() {
    use fret_core::semantics::SemanticsFlags;

    for (policy, stays_open) in [("", false), (", close_on_select: false", true)] {
        let mut ui = mount_registry_fixture(
            "app",
            "Fixture",
            format!(
                r#"@fret(1)

import {{ dark }} from "@fret_ui/app/themes/dark.fret"
import {{ Select }} from "@fret_ui/app/components/select.fret"

export component Fixture() {{
    state choice: RowKey? = "Pine"
    state open: Bool? = false
    col(w: 280px, h: 280px) @theme(apply: dark) {{
        Select(value <=> choice, open <=> open, items: ["Pine", "Oak", "Birch"]{policy})
    }}
}}
"#
            ),
            (280.0, 280.0),
            DataStore::new(),
        );
        ui.pump(Duration::ZERO).unwrap();
        ui.click(&Finder::Key("select_trigger"), true).unwrap();
        ui.pump(Duration::from_millis(160)).unwrap();
        let panel = keyed(&ui, "select_options");
        assert!(ui.tree.layers().contains(panel));
        ui.click(
            &Finder::Role(SemanticsRole::Option).and(Finder::Label("Oak")),
            true,
        )
        .unwrap();
        ui.pump(Duration::from_millis(160)).unwrap();
        let select = ui.base.control(keyed(&ui, "select")).unwrap();
        let trigger = keyed(&ui, "select_trigger");
        let expanded = |ui: &FretTester| {
            ui.tree
                .semantic_node(trigger)
                .unwrap()
                .flags
                .contains(SemanticsFlags::EXPANDED)
        };
        assert_eq!(
            ui.base.state(select).unwrap().accepted_value().as_str(),
            Some("Oak")
        );
        assert_eq!(expanded(&ui), stays_open);
        if stays_open {
            assert!(ui.tree.layers().contains(panel));
            key(&mut ui, KeyCode::Escape);
            ui.pump(Duration::from_millis(160)).unwrap();
            assert!(!expanded(&ui));
            assert_eq!(ui.tree.focused(), Some(trigger));
        }
    }
}

#[test]
fn checkable_menu_entries_can_override_the_enclosing_close_policy() {
    for (registry, module, template, label_param, radio, trigger_slot) in [
        ("app", "menu", "Menu", "trigger_label", r#""radio""#, ""),
        (
            "studio",
            "context_menu",
            "ContextMenu",
            "label",
            "Radio",
            r#"slot trigger { text("Options") }"#,
        ),
    ] {
        let mut ui = mount_registry_fixture(
            registry,
            "Fixture",
            format!(
                r#"@fret(1)

import "./themes/dark.fret"

import "./components/{module}.fret"

export component Fixture() {{
    col(w: 320px, h: 240px, bg: $surface.base) {{
        {template}({label_param}: "Options", close_on_select: false, items: [
                            {{ id: "check", label: "Show guides", default_checked: false }},
                            {{ id: "radio", label: "Snap to grid", kind: {radio}, close_on_select: true }},
                        ]) {{ {trigger_slot} }}
    }}
}}
"#
            ),
            (320.0, 240.0),
            DataStore::new(),
        );
        ui.pump(Duration::ZERO).unwrap();
        ui.click(&Finder::Key("menu_trigger"), true).unwrap();
        ui.pump(Duration::from_millis(160)).unwrap();
        let [checkbox] = Finder::Role(SemanticsRole::MenuItemCheckBox)
            .find(&ui.snapshot())
            .try_into()
            .unwrap();
        let menu = Finder::Role(SemanticsRole::Menu);
        assert_eq!(ui.tree.focused(), Some(checkbox));
        key(&mut ui, KeyCode::Enter);
        ui.pump(Duration::ZERO).unwrap();
        assert!(
            ui.tree
                .pseudo_state(checkbox)
                .contains(PseudoState::CHECKED)
        );
        assert_eq!(menu.find(&ui.snapshot()).len(), 1);

        ui.click(&Finder::Role(SemanticsRole::MenuItemRadio), true)
            .unwrap();
        ui.pump(Duration::from_millis(160)).unwrap();
        assert!(menu.find(&ui.snapshot()).is_empty());
    }
}

#[test]
fn number_field_formats_precision_and_commits_a_cleared_nullable_value() {
    use fret_core::NodeKind;

    let mut ui = mount_registry_fixture(
        "app",
        "Fixture",
        r#"@fret(1)

import { dark } from "@fret_ui/app/themes/dark.fret"
import { NumberField } from "@fret_ui/app/components/field.fret"

export component Fixture() {
    state amount: Number? = 1.5
    col(w: 260px, h: 120px) @theme(apply: dark) {
        NumberField(value <=> amount, precision: 2, allow_empty: true)
    }
}
"#
        .into(),
        (260.0, 120.0),
        DataStore::new(),
    );
    ui.pump(Duration::ZERO).unwrap();
    let editor = keyed(&ui, "number_input");
    assert_eq!(
        ui.tree.text_content(editor).map(|text| text.as_str()),
        Some("1.50")
    );
    ui.click(&Finder::Key("number_input"), true).unwrap();
    assert!(ui.tree.set_text_selection_utf16(editor, [0, 4]));
    key(&mut ui, KeyCode::Backspace);
    key(&mut ui, KeyCode::Enter);
    ui.pump(Duration::ZERO).unwrap();
    let number = ui.tree.parent(keyed(&ui, "number_frame")).unwrap();
    let control = ui.base.control(number).unwrap();
    assert_eq!(
        ui.base.state(control).unwrap().accepted_value(),
        &UiValue::Null
    );
}

#[test]
fn file_dropzone_keyboard_browse_and_invalid_drag_feedback_are_distinct() {
    use fret_render::BorderStyle;

    let mut store = DataStore::new();
    let disabled = store.path("disabled");
    let invalid = store.path("invalid");
    assert!(store.set(disabled, false.into()));
    assert!(store.set(invalid, false.into()));
    let mut ui = mount_registry_fixture(
        "app",
        "Fixture",
        r#"@fret(1)

import { dark } from "@fret_ui/app/themes/dark.fret"
import { FileDropzone } from "@fret_ui/app/components/file_dropzone.fret"

extern readonly disabled: Bool

extern readonly invalid: Bool

action browse()

export component Fixture() {
    col(w: 320px, h: 220px) @theme(apply: dark) {
        FileDropzone(show_browse: true, disabled: disabled, invalid: invalid) {
            on browse => emit browse()
        }
    }
}
"#
        .into(),
        (320.0, 220.0),
        store,
    );
    ui.pump(Duration::ZERO).unwrap();
    let zone = keyed(&ui, "file_dropzone");
    let [browse] = Finder::Role(SemanticsRole::Button)
        .and(Finder::Label("Browse files"))
        .find(&ui.snapshot())
        .try_into()
        .unwrap();
    let hint = keyed(&ui, "file_dropzone_keyboard_hint");
    assert_eq!(
        ui.tree.semantic_node(browse).unwrap().described_by,
        Some(hint)
    );
    key(&mut ui, KeyCode::Tab);
    assert_eq!(ui.tree.focused(), Some(browse));
    key(&mut ui, KeyCode::Enter);
    let actions = ui.take_output().actions;
    assert_trigger(&ui, &actions, browse, "browse");

    let hover = |ui: &mut FretTester| {
        let bounds = ui.tree.bounds(zone).unwrap();
        ui.dispatch(InputEvent::ExternalFileHover {
            paths: vec![PathBuf::from("image.png")],
            point: [bounds.x + 4.0, bounds.y + 4.0],
        });
        ui.pump(Duration::from_millis(100)).unwrap();
    };
    let border = |style: &fret_core::NodeStyle| {
        style
            .decoration
            .as_ref()
            .map_or(BorderStyle::Solid, |decoration| decoration.border_style)
    };
    let resting = ui.tree.style(zone).unwrap();
    assert_eq!(border(&resting), BorderStyle::Dashed);
    hover(&mut ui);
    let dragging = ui.tree.style(zone).unwrap();
    assert_ne!(dragging.background, resting.background);
    assert_eq!(border(&dragging), BorderStyle::Solid);
    assert!(ui.store.set(invalid, true.into()));
    hover(&mut ui);
    let invalid_drag = ui.tree.style(zone).unwrap();
    assert_ne!(invalid_drag.background, dragging.background);
    assert_eq!(border(&invalid_drag), BorderStyle::Solid);
    assert!(ui.store.set(disabled, true.into()));
    hover(&mut ui);
    assert_ne!(
        ui.tree.style(zone).unwrap().background,
        invalid_drag.background
    );
    assert!(!ui.tree.pseudo_state(zone).contains(PseudoState::DRAG_OVER));
}

#[test]
fn party_damage_trail_and_timeline_track_states_follow_host_updates() {
    let source = r#"@fret(1)

import { StudioTokens } from "@fret_ui/studio/themes/dark.fret"

import { TimelineEditor } from "@fret_ui/studio/components/timeline_editor.fret"

import { PartyFrame } from "@fret_ui/game/components/party_frame.fret"

extern readonly downed: Bool

export component Fixture() {
    row(w: 704px, h: 220px, bg: $StudioTokens.surface.base) {
        PartyFrame(members: [{ id: 1u64, name: "Avery", role_label: "Scout",
                health: 0.4, ghost: 0.75, shield: 0.2, downed: downed }])
        TimelineEditor(
            rows: [
                { id: 2u64, label: "Position", top: 0px, height: 28px, group: false,
                  child: false, collapsed: false, muted: downed, locked: false, selected: false },
                { id: 3u64, label: "Rotation", top: 28px, height: 28px, group: false,
                  child: false, collapsed: false, muted: false, locked: downed, selected: false },
            ],
            w: 420px,
            h: 220px,
        )
    }
}
"#;
    let blueprint = crate::package_fixtures::fixture(source);
    let mut store = DataStore::new();
    let downed = store.path("downed");
    assert!(store.set(downed, false.into()));
    let mut ui = mount_registry_blueprint("studio", "Fixture", blueprint, (704.0, 220.0), store);
    ui.pump(Duration::ZERO).unwrap();
    let [health] = Finder::Role(SemanticsRole::ProgressIndicator)
        .find(&ui.snapshot())
        .try_into()
        .unwrap();
    let track = ui.tree.children(health)[1];
    let ghost = ui.tree.children(track)[0];
    let trail_fraction = |ui: &FretTester| {
        let width = ui.tree.bounds(ghost).unwrap().width;
        ui.tree.visual_bounds(ghost).map_or(0.0, |bar| bar.width) / width
    };
    let initial_trail = trail_fraction(&ui);
    assert!((initial_trail - 0.75).abs() < 0.001, "{initial_trail}");

    assert!(ui.store.set(downed, true.into()));
    ui.pump(Duration::ZERO).unwrap();
    assert_eq!(trail_fraction(&ui), 0.0);
    assert_eq!(
        ui.tree
            .semantic_node(health)
            .unwrap()
            .numeric
            .unwrap()
            .value,
        0.0
    );
    let snapshot = ui.snapshot();
    for label in ["Downed", "Position, muted", "Rotation, locked"] {
        assert_eq!(Finder::Label(label).find(&snapshot).len(), 1, "{label}");
    }
    assert_ne!(keyed(&ui, "timeline_mute"), keyed(&ui, "timeline_lock"));
}

#[test]
fn menu_checks_settle_with_host_receipts_and_local_defaults() {
    use fret_base::{WriteOutcome, WriteRejection};
    use fret_core::semantics::{SemanticsFlags, SemanticsRole};

    fn entry(name: &str) -> Finder<'_> {
        let role = if name.contains("radio") {
            SemanticsRole::MenuItemRadio
        } else {
            SemanticsRole::MenuItemCheckBox
        };
        Finder::Role(role).and(Finder::Label(name))
    }

    let items = |radio_kind: &str, host_check: bool, host_radio: bool, local_default: bool| {
        [
            record([
                ("id", 10.into()),
                ("label", "Host check".into()),
                ("checked", UiValue::Bool(host_check)),
                ("default_checked", true.into()),
            ]),
            record([
                ("id", 11.into()),
                ("label", "Host radio A".into()),
                ("kind", radio_kind.into()),
                ("group", "host".into()),
                ("checked", UiValue::Bool(!host_radio)),
            ]),
            record([
                ("id", 12.into()),
                ("label", "Host radio B".into()),
                ("kind", radio_kind.into()),
                ("group", "host".into()),
                ("checked", UiValue::Bool(host_radio)),
            ]),
            record([
                ("id", "check".into()),
                ("label", "Local check".into()),
                ("default_checked", UiValue::Bool(local_default)),
            ]),
            record([
                ("id", "radio-a".into()),
                ("label", "Local radio A".into()),
                ("kind", radio_kind.into()),
                ("group", "local".into()),
                ("default_checked", true.into()),
            ]),
            record([
                ("id", "radio-b".into()),
                ("label", "Local radio B".into()),
                ("kind", radio_kind.into()),
                ("group", "local".into()),
            ]),
        ]
    };
    for (registry, module, item_type, radio_kind, menu) in [
        (
            "app",
            "menu",
            "MenuItem",
            "radio",
            r#"Menu(trigger_label: "Options", items: entries, check_request: check)"#,
        ),
        (
            "studio",
            "context_menu",
            "MenuEntry",
            "Radio",
            r#"
ContextMenu(label: "Options", items: entries, check_request: check) {
    fill trigger {
        text("Options")
    }
}
"#,
        ),
    ] {
        let items = |host_check, host_radio, local_default| {
            items(radio_kind, host_check, host_radio, local_default)
        };
        let mut store = DataStore::new();
        set_list(&mut store, "entries", items(false, false, true));
        let entries = store.path("entries");
        let mut ui = mount_registry_fixture(
            registry,
            "Fixture",
            format!(
                r#"@fret(1)

import "./components/{module}.fret"

import "./themes/dark.fret"

extern entries: List<{item_type}>

action check(MenuCheckRequest) = "test.menu.check"

export component Fixture() {{
    col(w: 100%, h: 100%, align_x: .start) {{
        {menu}
    }}
}}
"#,
            ),
            (420.0, 380.0),
            store,
        );
        let open = |ui: &mut FretTester| {
            ui.click(&Finder::Key("menu_trigger"), true).unwrap();
            ui.pump_until_settled().unwrap();
            assert!(ui.take_output().actions.is_empty());
        };
        let check_state = |ui: &FretTester, name, checked| {
            let [node] = entry(name).find(&ui.snapshot()).try_into().unwrap();
            assert_eq!(
                ui.tree
                    .semantic_flags(node)
                    .contains(SemanticsFlags::CHECKED),
                checked,
                "{registry}: {name}"
            );
            node
        };
        let request = |ui: &mut FretTester, name, source, id, next| {
            ui.click(&entry(name), true).unwrap();
            let actions = ui.take_output().actions;
            assert!(
                matches!(actions.as_slice(),
                    [UiAction::Trigger { action, source: actual, payload: Some(payload), .. }]
                        if *actual == source
                            && ui.store.action_interner().resolve(*action) == Some("test.menu.check")
                            && *payload == record([("key", UiValue::I64(id)), ("checked", UiValue::Bool(next))])
                ),
                "{registry}: {actions:?}"
            );
            actions.into_iter().next().unwrap()
        };
        ui.pump(Duration::ZERO).unwrap();
        open(&mut ui);
        let host_check = check_state(&ui, "Host check", false);
        let action = request(&mut ui, "Host check", host_check, 10, true);
        check_state(&ui, "Host check", false);
        assert!(ui.acknowledge_base_write(
            &action,
            WriteOutcome::Rejected(WriteRejection {
                code: "veto".into(),
                message: "Rejected".into()
            })
        ));
        ui.pump(Duration::ZERO).unwrap();
        check_state(&ui, "Host check", false);
        let action = request(&mut ui, "Host check", host_check, 10, true);
        set_list(&mut ui.store, "entries", items(true, false, false));
        assert!(ui.acknowledge_base_write(
            &action,
            WriteOutcome::Accepted {
                canonical: true.into(),
                revision: ui.store.revision(entries).unwrap(),
            }
        ));
        ui.pump(Duration::ZERO).unwrap();
        check_state(&ui, "Host check", true);
        check_state(&ui, "Local check", true);
        ui.click(&entry("Local check"), true).unwrap();
        check_state(&ui, "Local check", false);
        check_state(&ui, "Local radio A", true);
        ui.click(&entry("Local radio B"), true).unwrap();
        check_state(&ui, "Local radio A", false);
        check_state(&ui, "Local radio B", true);
        assert!(ui.take_output().actions.is_empty());

        let host_radio = check_state(&ui, "Host radio B", false);
        let action = request(&mut ui, "Host radio B", host_radio, 12, true);
        check_state(&ui, "Host radio A", true);
        check_state(&ui, "Host radio B", false);
        assert!(ui.acknowledge_base_write(
            &action,
            WriteOutcome::Rejected(WriteRejection {
                code: "veto".into(),
                message: "Rejected".into()
            })
        ));
        set_list(&mut ui.store, "entries", items(false, true, true));
        ui.pump(Duration::ZERO).unwrap();
        key(&mut ui, KeyCode::Escape);
        ui.pump_until_settled().unwrap();
        open(&mut ui);
        check_state(&ui, "Host check", false);
        check_state(&ui, "Host radio A", false);
        check_state(&ui, "Host radio B", true);
        check_state(&ui, "Local check", false);
        check_state(&ui, "Local radio B", true);
    }
}

#[test]
fn studio_asset_picker_empty_message_follows_the_host_results() {
    for bind_empty in [false, true] {
        let mut store = DataStore::new();
        let open = store.path("picker_open");
        let query = store.path("asset_query");
        let empty = store.path("results_empty");
        assert!(store.set(open, true.into()));
        assert!(store.set(query, text("")));
        assert!(store.set(empty, false.into()));
        let body = if bind_empty {
            "AssetPickerPopover(open: picker_open, query: asset_query, empty: results_empty)"
        } else {
            "AssetPickerPopover(open: picker_open, query: asset_query)"
        };
        let mut ui = mount_studio_component(body, store);
        let results = keyed(&ui, "asset_picker_results");
        let control = ui.base.control(results).unwrap();
        ui.with_mount(|tree, store, base, _| {
            base.set_tree_view_rows(
                tree,
                store,
                control,
                [
                    fret_base::TreeRow::new("mesh", "Mesh"),
                    fret_base::TreeRow::new("texture", "Texture"),
                ],
            )
            .unwrap();
        })
        .unwrap();
        ui.pump(Duration::ZERO).unwrap();

        let row = ui
            .base
            .tree_view(control)
            .unwrap()
            .row_node("mesh")
            .unwrap();
        assert_eq!(
            ui.tree.semantic_node(row).unwrap().label.as_deref(),
            Some("Mesh")
        );
        let message = Finder::Key("asset_picker_empty");
        assert!(message.find(&ui.snapshot()).is_empty());
        if bind_empty {
            ui.base
                .set_tree_view_rows(&mut ui.tree, &mut ui.store, control, [])
                .unwrap();
            assert!(ui.store.set(empty, true.into()));
            ui.pump(Duration::ZERO).unwrap();
            assert!(
                ui.base
                    .tree_view(control)
                    .unwrap()
                    .row_node("mesh")
                    .is_none()
            );
            assert_eq!(message.find(&ui.snapshot()).len(), 1);
        } else {
            ui.click(
                &Finder::Role(fret_core::semantics::SemanticsRole::TreeItem)
                    .and(Finder::Label("Mesh")),
                true,
            )
            .unwrap();
            key(&mut ui, KeyCode::Arrow(fret_core::NavDirection::Down));
            ui.pump_until_settled().unwrap();
            let active = ui
                .base
                .tree_view(control)
                .unwrap()
                .row_node("texture")
                .unwrap();
            assert_eq!(ui.tree.focused(), Some(results));
            assert!(
                ui.tree
                    .pseudo_state(results)
                    .contains(PseudoState::FOCUS_VISIBLE)
            );
            assert_eq!(ui.tree.state_attr(active, "data-active"), Some("true"));
            assert!(ui.tree.pseudo_state(row).contains(PseudoState::SELECTED));
            assert!(!ui.tree.pseudo_state(active).contains(PseudoState::SELECTED));
            assert_eq!(
                ui.tree.visual_bounds(active).unwrap().width,
                ui.tree.visual_bounds(results).unwrap().width,
            );
            let ring = ui.tree.style(results).unwrap().decoration.unwrap();
            assert!(ring.ring_width > 0.0);
            let outline = ui.tree.style(active).unwrap().decoration.unwrap();
            assert!(
                outline
                    .shadows
                    .iter()
                    .any(|shadow| shadow.inset && shadow.spread == 2.0)
            );
            cpu_preview::write(&ui, "studio-asset-picker-keyboard");
        }
    }
}

#[test]
fn studio_inspector_discloses_locally_and_through_the_host_binding() {
    use fret_core::semantics::SemanticsFlags;

    let mut store = DataStore::new();
    let expanded = store.path("inspector.expanded");
    assert!(store.set(expanded, false.into()));
    let mut tester = mount_studio_component(
        r#"
InspectorSection(label: "Local", expanded: false) {
    text("Local body")
}
InspectorSection(label: "Controlled", expanded <=> inspector_expanded) {
    text("Controlled body")
}
"#,
        store,
    );
    let find_button = |tester: &FretTester, label| {
        let [button] = Finder::Label(label)
            .and(Finder::Role(SemanticsRole::Button))
            .find(&tester.snapshot())
            .try_into()
            .unwrap();
        button
    };
    let local = find_button(&tester, "Local");
    let host = find_button(&tester, "Controlled");
    for button in [local, host] {
        let flags = tester.tree.semantic_flags(button);
        assert!(flags.contains(SemanticsFlags::COLLAPSED));
        assert!(!flags.contains(SemanticsFlags::CHECKED));
    }

    tester
        .click(
            &Finder::Label("Local").and(Finder::Role(SemanticsRole::Button)),
            true,
        )
        .unwrap();
    tester.pump(Duration::from_millis(30)).unwrap();
    let expanded_chevron = tester.tree.find_by_key(local, "expanded_chevron").unwrap();
    let collapsed_chevron = tester.tree.find_by_key(local, "collapsed_chevron").unwrap();
    assert_eq!(tester.tree.style(expanded_chevron).unwrap().opacity, 1.0);
    assert_eq!(tester.tree.style(collapsed_chevron).unwrap().opacity, 0.0);
    assert!(
        tester
            .tree
            .semantic_flags(local)
            .contains(SemanticsFlags::EXPANDED)
    );
    assert!(tester.take_output().actions.is_empty());

    tester
        .click(
            &Finder::Label("Controlled").and(Finder::Role(SemanticsRole::Button)),
            true,
        )
        .unwrap();
    assert!(
        tester
            .tree
            .semantic_flags(host)
            .contains(SemanticsFlags::COLLAPSED)
    );
    let controlled_section = tester
        .tree
        .parent(tester.tree.parent(host).unwrap())
        .unwrap();
    accept_write(
        &mut tester,
        controlled_section,
        expanded,
        true,
        ExpectedWrite::AtomicBase,
        (ChangeSource::Mouse, ChangeReason::TriggerToggle),
    );
    assert!(
        tester
            .tree
            .semantic_flags(host)
            .contains(SemanticsFlags::EXPANDED)
    );
}

#[test]
fn studio_dock_hover_survives_widget_reconciliation() {
    let mut pack = RegistryFixture::read("studio");
    for palette in ["dark", "light", "high-contrast"] {
        let mut tester = mount_gallery(
            revision(&mut pack, palette, STUDIO_SIZE, "", false),
            STUDIO_SIZE,
            false,
        );
        let finder = Finder::Label("Timeline").and(Finder::Role(SemanticsRole::Tab));
        let [tab] = finder.find(&tester.snapshot()).try_into().unwrap();
        let idle = tester.tree.style(tab).unwrap().background;
        tester.hover(&finder, true).unwrap();
        tester.pump(Duration::from_millis(30)).unwrap();
        let hovered = token(&tester, "$surface.hover");
        let intermediate = tester.tree.style(tab).unwrap().background;
        assert_ne!(intermediate, idle, "{palette}");
        assert_ne!(intermediate, hovered, "{palette}");
        tester.pump(Duration::from_millis(50)).unwrap();
        assert_eq!(
            tester.tree.style(tab).unwrap().background,
            hovered,
            "{palette}"
        );
    }
}

#[test]
fn studio_vec3_writes_vector_channels_and_forwards_property_actions() {
    use fret_core::{NavDirection, input::EditPhase};
    use fret_data::expr::VectorChannel;

    let mut store = DataStore::new();
    let position = store.path("position");
    assert!(store.set(position, UiValue::Vec3([1.0, 2.0, 3.0])));
    let explicit_x = store.path("position.x");
    assert!(store.set(explicit_x, 99.0.into()));
    let mut tester = mount_studio_component(
        r#"
        Vec3Row &bound(value <=> position, label: "Translation", step: 1, overridden: true, keyframed: true, mixed: true, can_reset: true, can_keyframe: true) {
            on reset => emit position_reset("translation")
            on keyframe => emit position_keyframe("translation")
        }
        Vec3Row &explicit(x <=> position_x, read_only: true, reason: "Imported file", can_copy: true) {
            on copy => emit position_copy("translation")
        }
        "#,
        store,
    );
    let axis = |tester: &FretTester, label| {
        let [input] = Finder::Label(label)
            .find(&tester.snapshot())
            .try_into()
            .unwrap();
        input
    };
    for (label, value, channel) in [
        ("Translation X", 1.0, VectorChannel::X),
        ("Translation Y", 2.0, VectorChannel::Y),
        ("Translation Z", 3.0, VectorChannel::Z),
    ] {
        let input = axis(&tester, label);
        assert_eq!(
            tester
                .tree
                .semantic_node(input)
                .unwrap()
                .numeric
                .unwrap()
                .value,
            value
        );
        assert!(tester.tree.set_focus_in(tester.root(), input));
        key(&mut tester, KeyCode::Arrow(NavDirection::Up));
        let output = tester.take_output();
        assert!(
            output.actions.iter().any(|action| matches!(action,
                UiAction::SetPath { path, channel: Some(target), phase: EditPhase::Commit, .. }
                    if *path == position && *target == channel
            )),
            "{label}: {output:?}"
        );
    }
    let explicit = axis(&tester, "Position X");
    assert_eq!(
        tester
            .tree
            .semantic_node(explicit)
            .unwrap()
            .numeric
            .unwrap()
            .value,
        99.0
    );
    assert!(
        tester
            .tree
            .semantic_flags(explicit)
            .contains(fret_core::semantics::SemanticsFlags::READ_ONLY)
    );
    let [reason] = Finder::Label("Imported file")
        .find(&tester.snapshot())
        .try_into()
        .unwrap();
    assert_eq!(
        tester.tree.semantic_node(reason).unwrap().label.as_deref(),
        Some("Imported file")
    );
    for label in ["Position X", "Position Y", "Position Z"] {
        assert_eq!(
            tester
                .tree
                .semantic_node(axis(&tester, label))
                .unwrap()
                .described_by,
            Some(reason),
            "{label}"
        );
    }
    assert!(tester.tree.semantic_node(keyed(&tester, "mixed")).is_some());
    for (node, action) in [
        ("reset", "position.reset"),
        ("keyframe", "position.keyframe"),
        ("copy", "position.copy"),
    ] {
        let button = keyed(&tester, node);
        let bounds = tester.tree.visual_bounds(button).unwrap();
        let point = [
            bounds.x + bounds.width * 0.5,
            bounds.y + bounds.height * 0.5,
        ];
        tester.dispatch(PointerPhase::Move([8.0, 0.0]).at(PointerId::Mouse, point));
        tester.pump(Duration::ZERO).unwrap();
        tester.click(&Finder::Key(node), true).unwrap();
        let output = tester.take_output();
        assert_trigger(&tester, &output.actions, button, action);
    }
}

#[test]
fn studio_log_console_filters_rows_and_exports_virtual_body_state() {
    let mut tester = mount_studio_component(
        r#"
        LogConsole &authored(rows: log, can_clear: false, view_height: 72px)
        LogConsole &external(can_clear: false) {
            fill body(search, info, warning, error, success) {
                text &projection(f"{search}|{info}|{warning}|{error}|{success}", key: "projection")
            }
        }
        "#,
        gallery_data(),
    );
    let [authored, external] = tester
        .tree
        .children(keyed(&tester, "component_fixture"))
        .try_into()
        .unwrap();
    let authored_search = tester.tree.find_by_key(authored, "search").unwrap();
    assert!(tester.tree.set_focus_in(tester.root(), authored_search));
    tester.dispatch(InputEvent::TextCommit("  TEXTURE PACK  ".into()));
    tester.pump(Duration::ZERO).unwrap();
    let [message] = Finder::Key("message")
        .find(&tester.snapshot())
        .try_into()
        .unwrap();
    assert!(
        matches!(tester.tree.text_content(message), Some(fret_core::text::TextContent::Plain(message)) if message == "Texture pack offline")
    );
    let warnings = Finder::Label("Show Warnings").find(&tester.snapshot());
    assert!(tester.tree.set_focus_in(tester.root(), warnings[0]));
    key(&mut tester, KeyCode::Space);
    tester.dispatch(InputEvent::KeyUp {
        stroke: KeyStroke {
            physical_key: None,
            key: KeyCode::Space,
            modifiers: Default::default(),
        },
    });
    tester.pump(Duration::ZERO).unwrap();
    assert!(Finder::Key("message").find(&tester.snapshot()).is_empty());
    assert!(
        tester.snapshot().nodes.iter().any(|node| matches!(
            tester.tree.text_content(node.id),
            Some(fret_core::text::TextContent::Plain(value)) if value == "No entries"
        )),
        "the authored console should show its empty state after filtering out the last row"
    );

    let search = tester.tree.find_by_key(external, "search").unwrap();
    assert!(tester.tree.set_focus_in(tester.root(), search));
    tester.dispatch(InputEvent::TextCommit("Active".into()));
    assert!(tester.tree.set_focus_in(tester.root(), warnings[1]));
    key(&mut tester, KeyCode::Space);
    tester.dispatch(InputEvent::KeyUp {
        stroke: KeyStroke {
            physical_key: None,
            key: KeyCode::Space,
            modifiers: Default::default(),
        },
    });
    tester.pump(Duration::ZERO).unwrap();
    let projection = keyed(&tester, "projection");
    assert_eq!(tester.tree.parent(projection), Some(external));
    assert!(
        matches!(tester.tree.text_content(projection), Some(fret_core::text::TextContent::Plain(value)) if value == "Active|true|false|true|true")
    );
    let mount = tester.mounted().unwrap();
    let instance = mount.instance(external).unwrap();
    assert_eq!(
        mount.get_local(&tester.store, instance, "search"),
        Some(&text("Active"))
    );
    assert_eq!(
        mount.get_local(&tester.store, instance, "warning"),
        Some(&false.into())
    );
}

#[test]
fn studio_context_menu_opens_at_the_keyboard_target_and_dispatches_the_command_id() {
    use fret_core::{
        CommandDescriptor, PseudoState, behaviors::PlacementTarget, input::Modifiers,
        semantics::SemanticsFlags,
    };

    let mut tester = mount_studio_component(
        r#"
ContextMenu(open: context_open, point: context_point, items: commands) {
    on open => emit open_menu()
    on dismiss => emit close_menu()
    on select(id) => emit menu_choose(id)
    fill target {
        button &source(key: "source", a11y_label: "Scene", w: 80px, h: 24px)
    }
}
"#,
        DataStore::new(),
    );
    let command = tester.store.action_interner_mut().intern("scene.rename");
    tester
        .tree
        .commands_mut()
        .register(CommandDescriptor::new(command, "Rename"));
    let source = keyed(&tester, "source");
    let root = tester.root();
    tester.tree.set_command_entity(source, Some(text("camera")));
    assert!(tester.tree.set_focus_in(root, source));
    let modifiers = Modifiers {
        shift: true,
        ..Default::default()
    };
    assert!(
        tester
            .dispatch(InputEvent::KeyDown {
                stroke: KeyStroke::logical(KeyCode::Function(10), modifiers),
                repeat: false,
            })
            .consumed
    );
    let opening = tester.take_output();
    let [
        UiAction::Trigger {
            source: anchor,
            point: Some(point),
            command_context: Some(context),
            ..
        },
    ] = opening.actions.as_slice()
    else {
        panic!("expected context invocation, got {:?}", opening.actions);
    };
    assert_eq!(context.entity(), Some(&text("camera")));
    assert_eq!(tester.tree.context_menu_point(root, *anchor), Some(*point));
    let panel = tester.tree.find_by_key(root, "context_panel").unwrap();
    assert!(
        tester
            .tree
            .set_next_layer_command_context(panel, Arc::clone(context))
    );
    let command_id = UiValue::I64(i64::from(command.0));
    set_list(
        &mut tester.store,
        "commands",
        [
            record([
                ("id", command_id.clone()),
                (
                    "label",
                    text(&tester.tree.commands().get(command).unwrap().label),
                ),
                ("icon", text("M4 12h16")),
                ("shortcut", text("F2")),
            ]),
            record([("id", text("divider")), ("separator", true.into())]),
            record([
                ("id", text("lock")),
                ("label", text("Lock")),
                ("kind", text("Checkbox")),
                ("checked", true.into()),
                ("disabled", true.into()),
            ]),
        ],
    );
    let point_path = tester.store.path("menu_point");
    assert!(tester.store.set(point_path, UiValue::Vec2(*point)));
    let open = tester.store.path("menu_open");
    assert!(tester.store.set(open, true.into()));
    tester.pump(Duration::ZERO).unwrap();
    let layer = tester.tree.surface_layers(root).next().unwrap();
    assert_eq!(layer.placement_target, Some(PlacementTarget::Point(*point)));
    assert_eq!(layer.root, panel);
    assert_eq!(
        tester
            .tree
            .semantic_node(keyed(&tester, "separator"))
            .unwrap()
            .role,
        SemanticsRole::Separator
    );
    let [check] = Finder::Role(SemanticsRole::MenuItemCheckBox)
        .find(&tester.snapshot())
        .try_into()
        .unwrap();
    assert_eq!(
        tester.tree.semantic_node(check).unwrap().role,
        SemanticsRole::MenuItemCheckBox
    );
    assert!(
        tester
            .tree
            .semantic_flags(check)
            .contains(SemanticsFlags::DISABLED | SemanticsFlags::CHECKED)
    );
    assert!(matches!(
        tester.tree.kind(keyed(&tester, "icon")),
        Some(fret_core::NodeKind::Icon(_))
    ));
    assert!(
        matches!(tester.tree.text_content(keyed(&tester, "shortcut")), Some(fret_core::text::TextContent::Plain(shortcut)) if shortcut == "F2")
    );
    key(&mut tester, KeyCode::Enter);
    let chosen = tester.take_output();
    let opening = chosen
        .actions
        .iter()
        .find_map(|action| match action {
            UiAction::Trigger {
                action,
                payload: Some(id),
                command_context,
                ..
            } if tester.store.action_interner().resolve(*action) == Some("menu.choose")
                && id == &command_id =>
            {
                command_context.as_deref()
            }
            _ => None,
        })
        .unwrap_or_else(|| {
            panic!(
                "expected menu choice with opening context: {:?}",
                chosen.actions
            )
        });
    assert!(tester.tree.execute_overlay_command(
        panel,
        command,
        opening,
        None,
        fret_core::ChangeSource::Keyboard
    ));
    assert!(
        tester
            .tree
            .pseudo_state(panel)
            .contains(PseudoState::EXITING)
    );
    assert!(tester.store.set(open, false.into()));
    tester.pump_until_settled().unwrap();
    assert!(tester.tree.surface_layers(root).next().is_none());
    assert_eq!(tester.tree.focused(), Some(source));
}

#[test]
fn studio_menu_bar_switches_to_the_hovered_menu() {
    let mut store = DataStore::new();
    let menu = |id, label, items: Vec<UiValue>| {
        record([
            ("id", text(id)),
            ("label", text(label)),
            ("items", UiValue::List(items.into())),
        ])
    };
    set_list(
        &mut store,
        "menus",
        [
            menu(
                "file",
                "File",
                vec![record([("id", text("new")), ("label", text("New"))])],
            ),
            menu(
                "edit",
                "Edit",
                vec![
                    record([("id", text("copy")), ("label", text("Copy"))]),
                    record([
                        ("id", text("snap")),
                        ("label", text("Snap")),
                        ("kind", text("Checkbox")),
                        ("default_checked", false.into()),
                    ]),
                ],
            ),
        ],
    );
    let mut tester = mount_studio_component(
        r#"MenuBar(menus: host_menus) {
    on select(id) => emit studio_command(id)
}"#,
        store,
    );
    let trigger = |label| Finder::Key("menu_trigger").and(Finder::Label(label));
    tester.click(&trigger("File"), true).unwrap();
    tester.pump(Duration::ZERO).unwrap();
    assert!(!Finder::Label("New").find(&tester.snapshot()).is_empty());
    tester.hover(&trigger("Edit"), false).unwrap();
    tester.pump(Duration::ZERO).unwrap();
    assert!(Finder::Label("New").find(&tester.snapshot()).is_empty());
    let [copy] = Finder::Role(SemanticsRole::MenuItem)
        .and(Finder::Label("Copy"))
        .find(&tester.snapshot())
        .try_into()
        .unwrap();
    assert_eq!(tester.tree.focused(), Some(copy));
    key(&mut tester, KeyCode::Arrow(fret_core::NavDirection::Down));
    let [snap] = Finder::Role(SemanticsRole::MenuItemCheckBox)
        .and(Finder::Label("Snap"))
        .find(&tester.snapshot())
        .try_into()
        .unwrap();
    assert_eq!(tester.tree.focused(), Some(snap));
    key(&mut tester, KeyCode::Enter);
    assert!(
        tester
            .tree
            .pseudo_state(snap)
            .contains(PseudoState::CHECKED)
    );
    let output = tester.take_output();
    assert!(output.actions.iter().any(|action| matches!(action,
        UiAction::Trigger { source, action, payload: Some(payload), .. }
            if *source == snap && tester.store.action_interner().resolve(*action) == Some("studio.command")
                && payload.as_str() == Some("snap")
    )), "expected the Snap command ID, got {:?}", output.actions);
}

#[test]
fn studio_split_panel_forwards_a_direct_value_binding() {
    use fret_core::{EditMode, EditPhase, NavDirection};

    let mut store = DataStore::new();
    let ratio = store.path("split_ratio");
    assert!(store.set(ratio, 0.25.into()));
    let mut tester = mount_studio_component(
        r#"
SplitPanel(ratio <=> split_ratio, label: "Resize views", reset_ratio: 0.5) {
    fill first {
        text("Left")
    }
    fill second {
        text("Right")
    }
}
"#,
        store,
    );
    let first = keyed(&tester, "first");
    assert!((tester.tree.bounds(first).unwrap().width - 140.0).abs() < 1.0);
    let divider = keyed(&tester, "divider");
    assert_eq!(tester.tree.bounds(divider).unwrap().width, 1.0);
    assert_eq!(
        tester.tree.semantic_node(divider).unwrap().role,
        SemanticsRole::Splitter
    );
    assert!(tester.tree.set_focus_in(tester.root(), divider));
    key(&mut tester, KeyCode::Arrow(NavDirection::Right));
    assert!(tester.take_output().actions.iter().any(|action| matches!(action,
        UiAction::SetPath { path, mode: EditMode::Absolute(UiValue::F64(value)), phase: EditPhase::Commit, .. }
            if *path == ratio && (*value - 0.3).abs() < 1e-6
    )));
}

#[test]
fn studio_breadcrumb_and_toolbar_buttons_render_registered_icon_paths() {
    use fret_core::NodeKind;
    use fret_render::{IconStyle, StrokeLineCap, StrokeLineJoin};

    let mut store = DataStore::new();
    set_list(
        &mut store,
        "path",
        [
            record([("id", text("root")), ("label", text("Assets"))]),
            record([("id", text("meshes")), ("label", text("Meshes"))]),
        ],
    );
    let checked = store.path("snap_enabled");
    assert!(store.set(checked, false.into()));
    let mut tester = mount_studio_component(
        r#"
Breadcrumb(items: path, navigable: true) {
    on select(id) => emit asset_folder(id)
}
IconButton(label: "Reset camera", icon: $Icons.reset) {
    on activate => emit camera_reset()
}
ToggleButton(label: "Snap orbit", icon: $Icons.pin, checked <=> snap_enabled)
"#,
        store,
    );
    let icon_path = |tester: &FretTester, node, token, width| {
        let Some(NodeKind::Icon(icon)) = tester.tree.kind(node) else {
            panic!("expected an icon");
        };
        let [path] = icon.paths() else {
            panic!("expected one stroke path");
        };
        let expected = tester
            .store
            .get(mounted_path(tester, token))
            .unwrap()
            .as_str()
            .unwrap();
        assert_eq!(path.data, expected);
        assert_eq!(path.style, IconStyle::Stroke { width });
        assert_eq!(path.line_cap, StrokeLineCap::Round);
        assert_eq!(path.line_join, StrokeLineJoin::Round);
    };
    icon_path(
        &tester,
        keyed(&tester, "separator"),
        "$icons::icon.chevron-right",
        3.0,
    );
    let reset = keyed(&tester, "icon_button");
    icon_path(
        &tester,
        tester.tree.children(reset)[0],
        "$icons::icon.reset",
        2.25,
    );
    let snap = keyed(&tester, "toggle_button");
    icon_path(
        &tester,
        tester.tree.children(snap)[0],
        "$icons::icon.pin",
        2.25,
    );
    for node in [reset, snap] {
        let bounds = tester.tree.bounds(node).unwrap();
        assert_eq!([bounds.width, bounds.height], [24.0, 24.0]);
    }
    tester.click(&Finder::Label("Reset camera"), true).unwrap();
    let output = tester.take_output();
    assert_trigger(&tester, &output.actions, reset, "camera.reset");
    let segment = keyed(&tester, "segment");
    tester.click(&Finder::Key("segment"), true).unwrap();
    let output = tester.take_output();
    assert!(matches!(output.actions.as_slice(),
        [UiAction::Trigger { source, action, payload: Some(id), .. }]
            if *source == segment && tester.store.action_interner().resolve(*action) == Some("asset.folder")
                && id.as_str() == Some("root")
    ));
    tester.click(&Finder::Label("Snap orbit"), true).unwrap();
    let control = keyed(&tester, "toggle_button_control");
    accept_write(
        &mut tester,
        control,
        checked,
        true,
        ExpectedWrite::Base(false.into()),
        (ChangeSource::Mouse, ChangeReason::TriggerToggle),
    );
    tester.hover(&Finder::Key("segment"), true).unwrap();
    tester.pump_until_settled().unwrap();
    assert_eq!(
        tester.tree.style(snap).unwrap().background,
        token(&tester, "$accent.subtle")
    );
}

#[test]
fn studio_toggle_button_click_action_accompanies_each_activation() {
    use fret_core::{
        EditMode, EditPhase,
        semantics::{SemanticActionRequest, SemanticsActions},
    };

    for activation in ["pointer", "keyboard", "semantics"] {
        let mut store = DataStore::new();
        let checked = store.path("checked");
        assert!(store.set(checked, false.into()));
        let mut ui = mount_studio_component(
            r#"ToggleButton(label: "Snap orbit", icon: $Icons.pin, checked <=> checked) {
    on activate => emit camera_snap("orbit")
}"#,
            store,
        );
        let control = keyed(&ui, "toggle_button_control");
        let trigger = keyed(&ui, "toggle_button");
        match activation {
            "pointer" => ui.click(&Finder::Key("toggle_button"), true).unwrap(),
            "keyboard" => {
                assert!(ui.tree.set_focus_in(ui.root(), trigger));
                key(&mut ui, KeyCode::Enter);
            }
            _ => assert!(ui.run_semantic_action(SemanticActionRequest {
                target: trigger,
                action: SemanticsActions::ACTIVATE,
                semantics_id: ui.tree.semantics_id(trigger),
                numeric: None,
            })),
        }
        let actions = ui.take_output().actions;
        let clicks: Vec<_> = actions
            .iter()
            .filter(|action| matches!(action, UiAction::Trigger { .. }))
            .collect();
        assert!(
            matches!(clicks.as_slice(), [UiAction::Trigger { source, action, payload: Some(payload), .. }]
            if *source == trigger && ui.store.action_interner().resolve(*action) == Some("camera.snap") && payload.as_str() == Some("orbit")),
            "{activation}: {actions:?}"
        );
        let edits: Vec<_> = actions
            .iter()
            .filter(|action| {
                matches!(
                    action,
                    UiAction::SetPath {
                        phase: EditPhase::Commit,
                        ..
                    }
                )
            })
            .collect();
        assert!(
            matches!(edits.as_slice(), [UiAction::SetPath { source, path, mode: EditMode::Absolute(UiValue::Bool(true)), .. }]
            if *source == control && *path == checked),
            "{activation}: {actions:?}"
        );
    }
}

#[test]
fn studio_high_contrast_theme_matches_the_surface_preference_and_contrast_targets() {
    let mut pack = RegistryFixture::read("studio");
    pack.replace(
        "contrast.fret",
        r#"@fret(1)

import "./themes/dark.fret"

import "./themes/high_contrast.fret"

export component Fixture() {
    frame &panel(key: "panel", w: 160px, h: 32px, bg: $surface.raised)
}
"#
        .to_owned(),
    );
    let mut tester = mount_gallery(pack.load("contrast.fret"), [160, 32], false);
    let panel = keyed(&tester, "panel");
    let scheme = tester
        .store
        .surface_environment_path(tester.tree.id(), tester.root(), "$env.color-scheme")
        .unwrap();
    assert!(tester.store.set(scheme, text("dark")));
    tester.pump(Duration::ZERO).unwrap();
    let dark = tester.tree.style(panel).unwrap().background;
    let preference = tester
        .store
        .surface_environment_path(tester.tree.id(), tester.root(), "$env.high-contrast")
        .unwrap();
    assert!(tester.store.set(preference, true.into()));
    tester.pump(Duration::ZERO).unwrap();
    let paint = |name: &str| {
        tester
            .store
            .get(mounted_path(&tester, name))
            .unwrap()
            .as_color()
            .unwrap()
    };
    assert_ne!(tester.tree.style(panel).unwrap().background, dark);
    assert_eq!(
        tester.tree.style(panel).unwrap().background,
        paint("$surface.raised")
    );
    let luminosity = |color: Color| 0.2126 * color.r + 0.7152 * color.g + 0.0722 * color.b;
    let contrast = |foreground: &str, background: &str| {
        let (fg, bg) = (luminosity(paint(foreground)), luminosity(paint(background)));
        (fg.max(bg) + 0.05) / (fg.min(bg) + 0.05)
    };
    for surface in [
        "$surface.base",
        "$surface.raised",
        "$surface.elevated",
        "$surface.overlay",
        "$surface.input",
        "$surface.hover",
        "$surface.pressed",
        "$accent.subtle",
    ] {
        for text in [
            "$text.primary",
            "$text.secondary",
            "$text.muted",
            "$text.disabled",
            "$axis.x.ink",
            "$axis.y.ink",
            "$axis.z.ink",
            "$axis.w.ink",
        ] {
            let minimum = if text == "$text.disabled" { 5.0 } else { 7.0 };
            assert!(contrast(text, surface) >= minimum, "{text} over {surface}");
        }
        for border in [
            "$border.subtle",
            "$border.default",
            "$border.strong",
            "$border.focus",
        ] {
            assert!(contrast(border, surface) >= 3.0, "{border} over {surface}");
        }
    }
    for status in ["info", "success", "warning", "danger"] {
        assert!(
            contrast(
                &format!("$status.{status}"),
                &format!("$status.{status}-tint")
            ) >= 7.0
        );
    }
    for accent in ["$accent.primary", "$accent.hover", "$accent.active"] {
        assert!(
            contrast("$text.on-accent", accent) >= 7.0,
            "text over {accent}"
        );
    }
}

fn set_gallery_palette(tester: &mut FretTester, palette: &str) {
    let name = if palette == "high-contrast" {
        "high_contrast"
    } else {
        palette
    };
    tester
        .with_mount(|tree, store, _, mount| mount.set_themes(tree, store, [name.into()]))
        .unwrap()
        .unwrap();
    tester.pump_until_settled().unwrap();
}

#[test]
fn app_gallery_keeps_checked_styles_in_rtl() {
    let mut pack = RegistryFixture::read("app");
    let source = revision(&mut pack, "light", APP_SIZE, "@fret_ui/app/", false);
    let mut ltr = mount_gallery(source.clone(), APP_SIZE, false);
    let mut rtl = mount_gallery(source, APP_SIZE, true);
    set_gallery_palette(&mut ltr, "light");
    set_gallery_palette(&mut rtl, "light");

    let parts = |tester: &FretTester| {
        let find_parent = |key, label| {
            let caption = tester
                .mounted()
                .unwrap()
                .live_nodes()
                .find(|&node| {
                    tester.tree.key(node) == Some(key)
                        && matches!(tester.tree.text_content(node), Some(fret_core::text::TextContent::Plain(text)) if text == label)
                })
                .unwrap_or_else(|| panic!("missing {label} {key}"));
            tester.tree.parent(caption).unwrap()
        };
        let track = keyed(tester, "switch_track");
        let thumb = keyed(tester, "switch_thumb");
        let balanced = find_parent("radio_caption", "Balanced");
        let dot = tester.tree.find_by_key(balanced, "radio_dot").unwrap();
        [
            ("Auto-save track", track),
            ("Auto-save thumb", thumb),
            ("Balanced marker", tester.tree.parent(dot).unwrap()),
            ("Balanced dot", dot),
            (
                "Workspace & Settings segment",
                find_parent("segment_caption", "Workspace & Settings"),
            ),
            (
                "Overview segment",
                find_parent("segment_caption", "Overview"),
            ),
        ]
    };
    for ((name, ltr_id), (_, rtl_id)) in parts(&ltr).into_iter().zip(parts(&rtl)) {
        let left = ltr.tree.style(ltr_id).unwrap();
        let right = rtl.tree.style(rtl_id).unwrap();
        assert_eq!(right.background, left.background, "{name} background");
        assert_eq!(right.corners, left.corners, "{name} corners");
        assert_eq!(right.border_color, left.border_color, "{name} border");
        assert_eq!(right.decoration, left.decoration, "{name} decoration");
        let [x, y] = ltr.tree.transform(ltr_id).unwrap_or_default().translate;
        let expected = if name == "Auto-save thumb" {
            assert!(x > 0.0, "checked thumb must translate in LTR");
            [-x, y]
        } else {
            [x, y]
        };
        assert_eq!(
            rtl.tree.transform(rtl_id).unwrap_or_default().translate,
            expected,
            "{name} translation"
        );
    }
}

#[test]
fn studio_gallery_uses_the_requested_palette_inside_the_viewport() {
    let mut pack = RegistryFixture::read("studio");
    for theme in ["light", "dark", "high-contrast"] {
        let blueprint = revision(&mut pack, theme, STUDIO_SIZE, "@fret_ui/studio/", false);
        let mut tester = mount_gallery(blueprint, STUDIO_SIZE, false);
        set_gallery_palette(&mut tester, theme);
        let background = |key| tester.tree.style(keyed(&tester, key)).unwrap().background;
        assert_eq!(
            background("studio_gallery"),
            background("viewport"),
            "{theme}"
        );
    }

    let blueprint = revision(&mut pack, "dark", STUDIO_SIZE, "@fret_ui/studio/", false);
    let mut tester = mount_gallery(blueprint, STUDIO_SIZE, false);
    let row = outliner(&tester).row_node("camera").unwrap();
    let label = tester.tree.find_by_key(row, "label").unwrap();
    for theme in ["light", "dark", "high-contrast", "light"] {
        set_gallery_palette(&mut tester, theme);
        assert_eq!(outliner(&tester).row_node("camera"), Some(row));
        assert_eq!(tester.tree.find_by_key(row, "label"), Some(label));
        assert_eq!(
            tester.tree.style(row).unwrap().background,
            token(&tester, "$surface.selected-secondary")
        );
        assert!(tester.tree.set_accessibility_focus(tester.root(), row));
        tester.pump(Duration::ZERO).unwrap();
        assert_eq!(
            tester.tree.style(row).unwrap().background,
            token(&tester, "$accent.subtle")
        );
        tester.tree.clear_focus_for_seat(fret_core::SeatId::PRIMARY);
        tester.pump(Duration::ZERO).unwrap();
        assert_eq!(
            tester.tree.style(label).unwrap().text_color,
            token(&tester, "$text.primary")
        );
    }
}

#[cfg(feature = "registry-goldens")]
fn compare_goldens(kind: &'static str, size: [u32; 2], cases: &[(&str, &str, bool)]) {
    let mut renderer = GoldenRenderer::new().unwrap();
    let mut pack = RegistryFixture::read(kind);
    let prefix = format!("@fret_ui/{kind}/");
    for &(case, theme, rtl) in cases {
        let source = revision(&mut pack, theme, size, &prefix, false);
        let mut tester = mount_gallery(source, size, rtl);
        set_gallery_palette(&mut tester, theme);
        let glyphs = tester.draw_list().glyphs();
        assert!(!glyphs.is_empty());
        assert!(
            glyphs.iter().all(|glyph| glyph.key.glyph_id != 0),
            "{kind}/{case} contains a .notdef glyph"
        );
        let capture = renderer.capture(&tester, size).unwrap();
        assert!(capture.stats.draw_calls > 0 && capture.stats.glyph_instances > 0);
        capture
            .assert_golden(
                &path(&format!("../fret-test/tests/goldens/{kind}-{case}.png")),
                GoldenTolerance {
                    // Allows ±3 UNORM8 LSB variance between Apple Metal and Vulkan linear-to-sRGB ROP rounding.
                    max_channel_delta: 3,
                    max_differing_pixels: 32,
                },
            )
            .unwrap();
    }
}

#[test]
#[cfg(feature = "registry-goldens")]
fn app_goldens_use_srgb_without_missing_glyphs() {
    compare_goldens(
        "app",
        APP_SIZE,
        &[
            ("light", "light", false),
            ("dark", "dark", false),
            ("rtl", "light", true),
            ("high-contrast", "high-contrast", false),
        ],
    );
}

#[test]
#[cfg(feature = "registry-goldens")]
fn app_checkbox_states_and_toast_dismiss_render_visible_strokes() {
    const SIZE: [u32; 2] = [320, 144];
    let mut pack = RegistryFixture::read("app");
    pack.replace(
        "icon-states.fret",
        r#"@fret(1)

import { AppTokens, Checkbox, Toast } from "@fret_ui/app"

export component Fixture() {
    state checked: Bool? = false
    col(w: 320px, h: 144px, pad: 8px, gap: 8px, bg: $AppTokens.surface.base) {
        Checkbox(checked <=> checked)
        Toast(open: true, show_dismiss: true)
    }
}
"#
        .into(),
    );
    let mut tester = mount_gallery(pack.load("icon-states.fret"), SIZE, false);
    tester.set_scale_factor(2.0).unwrap();
    let checked = mounted_path(&tester, "checked");
    let dismiss = keyed(&tester, "toast_dismiss");
    let [close_icon]: [_; 1] = tester.tree.children(dismiss).try_into().unwrap();
    let mut renderer = GoldenRenderer::new().unwrap();

    for (state, stroke_y, background_y) in
        [(UiValue::Bool(true), 8.0, 12.0), (UiValue::Null, 12.0, 8.0)]
    {
        assert!(tester.store.set(checked, state));
        tester.pump(Duration::ZERO).unwrap();
        let mark = keyed(&tester, "checkbox_glyph");
        let capture = renderer
            .capture(&tester, SIZE.map(|side| side * 2))
            .unwrap();
        let red_at = |node, x: f32, y: f32| {
            let bounds = tester.tree.content_bounds(node).unwrap();
            let x = 2.0 * (bounds.x + x * bounds.width / 24.0);
            let y = 2.0 * (bounds.y + y * bounds.height / 24.0);
            capture.image.pixel(x as u32, y as u32).unwrap()[0]
        };
        assert!(red_at(mark, 17.0, stroke_y) > 170);
        assert!(red_at(mark, 17.0, background_y) < 40);
        assert!(red_at(close_icon, 8.0, 8.0) < 175);
        assert!(red_at(close_icon, 16.0, 8.0) < 175);
        assert!(red_at(close_icon, 12.0, 6.0) >= 230);
    }
}

#[test]
#[cfg(feature = "registry-goldens")]
fn studio_goldens_use_srgb() {
    compare_goldens(
        "studio",
        STUDIO_SIZE,
        &[
            ("light", "light", false),
            ("dark", "dark", false),
            ("rtl", "light", true),
            ("hc", "high-contrast", false),
        ],
    );
}

#[path = "fixtures/packages.rs"]
mod package_fixtures;
