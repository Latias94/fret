use std::{collections::BTreeSet, fs, path::Path};

use fret_compiler::{
    CompileOptions, CompileOutput, MANIFEST_FILENAME, MemoryPackageFs, compile_package,
    format_source,
};
use fret_loader::{
    BundleRole, DOMAIN_HOSTABI, OP_LOAD_STATE, SafeBytes, SectionKind, blake3_64,
    blake3_128_domain, verify_flat_expr_dag_directory, verify_fretb_envelope,
    verify_host_bus_bindings,
};
use fret_syntax::ast::{AstNode, Component};

const STUDIO_PACKAGE: &str = "registries/fret-ui-studio";
const ICONS_PACKAGE: &str = "registries/fret-ui-icons";

const STUDIO_MODULES: [&str; 37] = [
    "src/components/asset_grid.fret",
    "src/components/asset_picker_popover.fret",
    "src/components/breadcrumb.fret",
    "src/components/canvas_editors.fret",
    "src/components/color_picker_popover.fret",
    "src/components/command_palette.fret",
    "src/components/context_menu.fret",
    "src/components/data_table.fret",
    "src/components/devtools.fret",
    "src/components/dock_tab_bar.fret",
    "src/components/icon_button.fret",
    "src/components/inspector_section.fret",
    "src/components/log_console.fret",
    "src/components/menu_bar.fret",
    "src/components/node_graph.fret",
    "src/components/outliner_row.fret",
    "src/components/property_row.fret",
    "src/components/scrub_number.fret",
    "src/components/split_panel.fret",
    "src/components/status_bar.fret",
    "src/components/timeline_editor.fret",
    "src/components/toggle_button.fret",
    "src/components/tool_strip.fret",
    "src/components/tree_outliner.fret",
    "src/components/vec3_row.fret",
    "src/components/vec_rows.fret",
    "src/components/workbench_color_picker.fret",
    "src/components/workbench_inspector.fret",
    "src/components/workbench_outliner.fret",
    "src/components/workbench_preview.fret",
    "src/gallery.fret",
    "src/index.fret",
    "src/themes/dark.fret",
    "src/themes/density.fret",
    "src/themes/high_contrast.fret",
    "src/themes/light.fret",
    "src/themes/slate_dark.fret",
];

const APP_MANIFEST: &str = r#"
[package]
name = "registry_studio"
version = "1.0.0"
role = "app"
entry = "src/main.fret"

[dependencies]
"@fret_ui/studio" = { path = "../registries/fret-ui-studio" }
"@fret_ui/icons" = { path = "../registries/fret-ui-icons" }
"#;

const APP_SOURCE: &str = r##"@fret(1)
import { Icons } from "@fret_ui/icons"
import {
    AssetGrid, AssetPickerPopover, AssetPickerRow, AssetReferenceField, AssetTile, Breadcrumb,
    CanvasEditors, ColorField, ColorPickerPalette, ColorPickerPopover, CommandPalette, ContextMenu,
    CurveEditor, DataTable, DevTools, DevToolsElement, DockTabBar, DopeSheet, Gallery, GalleryDensity, GalleryPalette,
    IconButton, InspectorSection, LogConsole, LogRow, MenuBar, NodeGraph, OutlinerRow, PreviewAssetRow,
    PreviewInspector, PropertyGroup, PropertyInspector, PropertyRow, ScrubNumber, SplitPanel, StatusBar,
    Submenu, TimelineEditor, ToggleButton, ToolStrip, TreeOutliner, TreeOutlinerRow, Vec2Row, Vec3Row,
    Vec4Row, WorkbenchColorPicker, WorkbenchInspector, WorkbenchOutliner, WorkbenchOutlinerRow,
    StudioTokens, compact, slate_dark, studio_comfortable, studio_dark, studio_high_contrast, studio_light, touch,
} from "@fret_ui/studio"

export component RegistryStudio() {
    state palette: GalleryPalette = .Dark
    state density: GalleryDensity = .Compact
    state split: Number = 0.42
    state selected_asset: RowKey? = 1u64
    state selected_assets: List<RowKey> = [1u64, 2u64]
    state scrub: Number? = 12.25
    state search: String = ""
    state picker_open: Bool = true
    state hex: String = "#336699"
    state timeline_mode: String = "DopeSheet"

    scroll_view(w: 1280dp, h: 900dp, axis: .y, bg: $StudioTokens.surface.frame)
        @theme(apply: [
            palette == .Light ? studio_light : palette == .Slate ? slate_dark : palette == .HighContrast ? studio_high_contrast : studio_dark,
            density == .Touch ? touch : density == .Comfortable ? studio_comfortable : compact,
        ]) {
        col(w: 1fr, gap: 8dp) {
            Gallery(w: 1fr, h: 740dp, palette <=> palette, density <=> density)
            MenuBar(menus: [{ id: 1u64, label: "File", items: [{ id: 2u64, label: "Open scene" }] }])
            Breadcrumb(items: [{ id: 1u64, label: "Scenes" }, { id: 2u64, label: "Observatory" }])
            DockTabBar(tabs: [{ id: 1u64, label: "Viewport", closable: true, dirty: true }])
            ToolStrip(tools: [
                { id: 1u64, label: "Show axes", icon: $Icons.check, shortcut: null, checked: true },
                { id: 2u64, label: "Frame", icon: null, shortcut: "F", checked: null },
            ])
            StatusBar(label: "Ready", frame: 48.0, fps: 24.0, metric: "2 assets")
            row(w: 1fr, gap: 8dp) {
                IconButton(label: "Reset", icon: $Icons.reset) {
                    override part trigger { bg: $StudioTokens.surface.hover }
                }
                ToggleButton(label: "Show overlays", icon: $Icons.layers)
                ContextMenu(items: [
                    { id: 1u64, label: "Show axes", kind: .Checkbox, checked: false, default_checked: true },
                    { id: 2u64, label: "Show grid", kind: .Checkbox, default_checked: true },
                ])
                Submenu(item: { id: 1u64, label: "View", items: [
                    { id: 2u64, label: "Perspective", kind: .Radio, group: "projection", checked: true },
                    { id: 3u64, label: "Orthographic", kind: .Radio, group: "projection", checked: false },
                ] })
                CommandPalette(commands: [{ id: 1u64, label: "Frame selection", shortcut: "F" }], query <=> search)
            }
            SplitPanel(w: 1fr, h: 320dp, value <=> split) {
                override part handle { bg: $StudioTokens.border.control }
                fill first {
                    InspectorSection(label: "Transform") {
                        fill {
                            PropertyGroup(label: "Telescope") {
                                fill {
                                    PropertyRow(label: "Scale", overridden: true, can_reset: true) {
                                        fill control(_, _, _, _) { ScrubNumber(value <=> scrub, accessible_name: "Scale", step: 0.01) }
                                    }
                                    Vec2Row(label: "Offset")
                                    Vec3Row(label: "Position", min: -100.0, max: 100.0, soft_min: -10.0, soft_max: 10.0, keyframe_state: .Keyed, can_keyframe: true)
                                    Vec4Row(label: "Rotation quaternion")
                                    ColorField(label: "Tint", swatch: #6792D4)
                                    AssetReferenceField(label: "Mesh", reference: "Telescope")
                                }
                            }
                        }
                    }
                }
                fill second {
                    WorkbenchInspector(model: { targets: [1u64], groups: [{ id: 1u64, label: "Camera", fields: [
                        { id: 1u64, label: "Focal length", path: "camera.lens", value: .Number(50.0) },
                        { id: 2u64, label: "Active", value: .Boolean(true) },
                        { id: 3u64, label: "Name", value: .Text("Camera") },
                        { id: 4u64, label: "Projection", value: .Choice(1u64), choices: [{ id: 1u64, label: "Perspective" }] },
                        { id: 5u64, label: "Tint", value: .Color(#6792D4) },
                    ] }] })
                }
            }
            PropertyInspector(h: 160dp)
            PreviewInspector(inventory: { options: [{ id: 1u64, name: "Mesh", label: "Preview mesh" }] })
            AssetGrid(assets: [{ id: 1u64, label: "Mesh" }], selection <=> selected_asset)
            AssetGrid(multiple: true, selected_keys <=> selected_assets, assets: [
                { id: 1u64, label: "Mesh" }, { id: 2u64, label: "Metal", icon: $Icons.material },
            ])
            AssetGrid(virtualized: true, selection <=> selected_asset) {
                fill virtual_rows {
                    AssetTile(asset_key: 2u64, label: "Metal") as part option = option
                }
            }
            AssetTile(asset_key: 1u64, label: "Metal", glyph: $Icons.material, selected: true)
            AssetPickerPopover(open <=> picker_open, query <=> search, items: [{ id: 1u64, label: "Mesh" }])
            AssetPickerPopover()
            AssetPickerRow(row_key: 1u64, label: "Mesh")
            PreviewAssetRow(asset: { id: 1u64, name: "Mesh", label: "Preview mesh" })
            WorkbenchColorPicker(color: #336699, label: "Light tint")
            ColorPickerPopover(picker_view: { linear: #336699, hex: "#336699" })
            ColorPickerPopover(hex <=> hex)
            ColorPickerPalette(swatches: { recent: [{ id: 1u64, color: #336699, display: #336699, label: "Slate blue" }] })
            TreeOutliner(items: [{ id: 1u64, label: "Scene", branch: true, expanded: true }])
            TreeOutliner()
            TreeOutlinerRow(item: { id: 1u64, label: "Camera" })
            OutlinerRow(label: "Mesh", row_key: 2u64, selected: true)
            WorkbenchOutliner(items: [{ id: 1u64, label: "Camera", glyph: $Icons.camera }], h: 160dp)
            WorkbenchOutlinerRow(item: { id: 2u64, label: "Light", glyph: $Icons.light })
            CanvasEditors()
            NodeGraph(h: 160dp, show_minimap_toggle: true, projection: { zoom: 1.25, selection_count: 2u64 })
            TimelineEditor(h: 256dp, mode <=> timeline_mode, snap_enabled: true, fps: 29.97, playhead: 2.0)
            DopeSheet(h: 140dp, rows: [{ id: "1", label: "Rotation", top: 0dp, height: 24dp, selected: true }])
            CurveEditor(h: 140dp, ruler: [{ id: "1", x: 32dp, major: true, label: "24" }])
            DataTable(columns: [{ id: 1u64, label: "Asset", sortable: true }, { id: 2u64, label: "Size", numeric: true }],
                rows: [{ id: 1u64, cells: [{ id: 1u64, label: "Mesh" }, { id: 2u64, label: "24 KiB", numeric: true }] }],
            )
            DataTable()
            LogConsole(rows: [{ id: 1u64, level: .Warning, message: "Material changed" }], collapsible: true)
            LogRow(entry: { id: 2u64, time: "12:03:05", level: .Info, message: "Imported 2 assets", repeats: 2 })
            DevTools(h: 280dp, elements: [{ id: 1u64, label: "Viewport" }])
            DevToolsElement(node: { id: 1u64, label: "Viewport", branch: true, expanded: true })
        }
    }
}
"##;

fn workspace() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

fn collect_files(root: &Path, directory: &Path, extension: &str, files: &mut BTreeSet<String>) {
    let entries = fs::read_dir(directory)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", directory.display()));
    for entry in entries {
        let entry = entry.expect("directory entry");
        let path = entry.path();
        if entry.file_type().expect("file type").is_dir() {
            collect_files(root, &path, extension, files);
        } else if path.extension().is_some_and(|ext| ext == extension) {
            let relative = path
                .strip_prefix(root)
                .expect("package-relative filename")
                .to_str()
                .expect("UTF-8 filename");
            files.insert(relative.replace('\\', "/"));
        }
    }
}

fn read_file(path: &Path) -> Vec<u8> {
    fs::read(path).unwrap_or_else(|error| panic!("failed to read {}: {error}", path.display()))
}

fn assert_manifest_filename(root: &Path) {
    let mut entries = fs::read_dir(root)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", root.display()));
    assert!(
        entries.any(|entry| entry.expect("directory entry").file_name() == "fret.toml"),
        "{} must contain an exact lowercase fret.toml directory entry",
        root.display()
    );
}

fn registry_fs() -> MemoryPackageFs {
    let mut package_fs = MemoryPackageFs::new();
    for package in [STUDIO_PACKAGE, ICONS_PACKAGE] {
        assert_manifest_filename(&workspace().join(package));
    }
    let mut files = BTreeSet::from([
        format!("{STUDIO_PACKAGE}/{MANIFEST_FILENAME}"),
        format!("{ICONS_PACKAGE}/{MANIFEST_FILENAME}"),
    ]);
    files.extend(STUDIO_MODULES.map(|module| format!("{STUDIO_PACKAGE}/{module}")));
    let studio_locales = workspace().join(STUDIO_PACKAGE).join("locales");
    if studio_locales.is_dir() {
        collect_files(workspace(), &studio_locales, "ftl", &mut files);
    }
    let icons = workspace().join(ICONS_PACKAGE);
    collect_files(workspace(), &icons.join("src"), "fret", &mut files);
    collect_files(workspace(), &icons.join("assets"), "svg", &mut files);
    for path in files {
        let bytes = read_file(&workspace().join(&path));
        package_fs.insert_bytes(path, bytes);
    }
    package_fs
}

fn compile_clean(
    package_fs: &MemoryPackageFs,
    root: &str,
    options: &CompileOptions,
) -> CompileOutput {
    let output = compile_package(package_fs, root, None, options);
    assert!(
        output.diagnostics.is_empty(),
        "{root} compilation diagnostics:\n{:#?}",
        output.diagnostics
    );
    output
}

#[test]
fn studio_inventory_exports_and_format_are_canonical() {
    let root = workspace().join(STUDIO_PACKAGE);
    assert_manifest_filename(&root);
    let mut actual = BTreeSet::new();
    collect_files(&root, &root, "fret", &mut actual);
    let legacy: Vec<_> = actual
        .iter()
        .filter(|path| !path.starts_with("src/"))
        .collect();
    assert!(legacy.is_empty(), "Studio modules outside src/: {legacy:?}");
    let expected = BTreeSet::from(STUDIO_MODULES.map(str::to_owned));
    assert_eq!(actual, expected, "Studio module inventory");

    let manifest_path = root.join(MANIFEST_FILENAME);
    let manifest = fs::read_to_string(&manifest_path).expect("Studio manifest");
    let manifest: toml::Table = manifest.parse().expect("Studio manifest TOML");
    let exports = manifest["exports"].as_table().expect("Studio exports");
    assert_eq!(exports.len(), STUDIO_MODULES.len() + 1);
    assert_eq!(exports["."].as_str(), Some("src/index.fret"));
    for module in STUDIO_MODULES {
        let public_path = format!("./{}", module.strip_prefix("src/").unwrap());
        assert_eq!(
            exports[&public_path].as_str(),
            Some(module),
            "{public_path}"
        );
        let source = fs::read_to_string(root.join(module))
            .unwrap_or_else(|error| panic!("failed to read {module}: {error}"));
        assert!(
            source.starts_with("@fret(1)\n"),
            "{module} must be a v1 module"
        );
        let formatted = format_source(&source)
            .unwrap_or_else(|error| panic!("failed to format {module}: {error:?}"));
        assert_eq!(formatted, source, "noncanonical formatting in {module}");
    }
}

#[test]
fn studio_library_compiles_cleanly() {
    let output = compile_clean(&registry_fs(), STUDIO_PACKAGE, &CompileOptions::default());
    assert!(output.fretb.is_none(), "Studio must compile as a library");
}

#[test]
fn linked_studio_app_compiles_and_verifies() {
    let mut package_fs = registry_fs();
    package_fs.insert_text("registry_studio/fret.toml", APP_MANIFEST);
    package_fs.insert_text("registry_studio/src/main.fret", APP_SOURCE);

    let options = CompileOptions::default();
    let output = compile_clean(&package_fs, "registry_studio", &options);
    let snapshot = output.abi_snapshot.expect("Studio App ABI snapshot");
    let bytes = output.fretb.expect("linked Studio App .fretb");
    let (header, sections) = verify_fretb_envelope(
        &bytes,
        Some(snapshot.host_schema_hash),
        &options.mount_profile,
        blake3_128_domain,
        |_, _| false,
    )
    .expect("verified linked Studio App envelope");
    assert_eq!(header.role, BundleRole::App);
    assert_eq!(header.presentation_hash, snapshot.presentation_hash);

    let section = |kind| {
        sections
            .iter()
            .flatten()
            .find(|entry| entry.kind == kind)
            .and_then(|entry| entry.slice(&bytes))
            .unwrap_or_else(|| panic!("missing {kind:?} section"))
    };
    let host_bus = section(SectionKind::HostBusBindings);
    let binding_hash = blake3_128_domain(DOMAIN_HOSTABI, &[], host_bus);
    assert_eq!(header.binding_hash, binding_hash);
    assert_eq!(snapshot.host_schema_hash, binding_hash);
    let host_bus = verify_host_bus_bindings(host_bus).expect("valid HostBusBindings section");
    let controller_hashes: BTreeSet<_> = (0..host_bus.header.control_wrap_count as usize)
        .map(|index| host_bus.control_wrap(index).unwrap().controller_tag_hash)
        .collect();
    for name in [
        "headless::ColorPicker",
        "headless::DataTable",
        "headless::GraphCanvas",
        "headless::DataGrid",
        "headless::Slider",
        "headless::TimelineCurveEditor",
        "headless::TimelineDopeSheet",
        "headless::TimelinePanes",
        "headless::TreeView",
    ] {
        assert!(
            controller_hashes.contains(&blake3_64(name.as_bytes())),
            "missing controller {name} in HostBusBindings"
        );
    }

    const LAYOUT: u8 = 1 << 0;
    const PAINT: u8 = 1 << 1;
    const TYPOGRAPHY: u8 = 1 << 3;
    for (component, part, mask) in [
        ("IconButton", "trigger", PAINT),
        ("ColorPickerPopover", "hex", PAINT | TYPOGRAPHY),
        ("AssetGrid", "grid", LAYOUT | PAINT),
        ("DataTable", "viewport", LAYOUT | PAINT),
        ("Gallery", "workspace", PAINT),
        ("StatusBar", "label", PAINT | TYPOGRAPHY),
    ] {
        assert_eq!(
            snapshot.export_parts.get(&(component.into(), part.into())),
            Some(&mask),
            "capabilities for {component}.{part}"
        );
    }
    for (path, tag) in [
        ("StudioTokens.surface.panel", 0),      // Color
        ("StudioDensityTokens.density.row", 1), // Length
        ("StudioTokens.font.body", 12),         // TextStyle
        ("Icons.check", 10),                    // AssetRef<Icon>
    ] {
        assert_eq!(
            snapshot
                .exported_tokens
                .get(path)
                .map(|abi| abi.slot_type_tag),
            Some(tag),
            "type of exported token {path}"
        );
    }

    assert_studio_entry_rom(
        SafeBytes(section(SectionKind::TemplateRom)),
        SafeBytes(section(SectionKind::StringAndSymPool)),
        section(SectionKind::FlatExprDag),
    );
}

fn studio_public_components() -> BTreeSet<String> {
    let root = workspace().join(STUDIO_PACKAGE);
    STUDIO_MODULES
        .iter()
        .flat_map(|module| {
            let source = fs::read_to_string(root.join(module)).expect("Studio module");
            let parsed = fret_syntax::parse(&source);
            let root = parsed.root();
            root.children()
                .filter_map(Component::cast)
                .filter(|component| component.visibility().is_some_and(|v| !v.is_package()))
                .map(|component| component.name().unwrap().syntax().text().to_owned())
                .collect::<Vec<_>>()
        })
        .collect()
}

fn assert_studio_entry_rom(rom: SafeBytes<'_>, strings: SafeBytes<'_>, dags: &[u8]) {
    const RENDER_COMPONENT: u16 = 1 << 0;
    let pool_start = 32 + strings.u32_le(0).unwrap() as usize * 8;
    let string = |id: u32| {
        let entry = 32 + id as usize * 8;
        let start = pool_start + strings.u32_le(entry).unwrap() as usize;
        let length = strings.u32_le(entry + 4).unwrap() as usize;
        std::str::from_utf8(strings.slice(start, length).unwrap()).expect("UTF-8 string pool entry")
    };

    let mut offset = 16;
    for _ in 0..rom.u32_le(0).unwrap() {
        let is_entry = string(rom.u32_le(offset + 4).unwrap()) == "RegistryStudio";
        let bindings = rom.u32_le(offset + 8).unwrap() as usize;
        let nodes = rom.u32_le(offset + 12).unwrap();
        offset += 16;
        let mut calls = BTreeSet::new();
        for _ in 0..nodes {
            let refs = usize::from(rom.u16_le(offset + 2).unwrap());
            let flags = rom.u16_le(offset + 16).unwrap();
            let words = usize::from(rom.u16_le(offset + 18).unwrap());
            if is_entry
                && rom.u16_le(offset) == Some(fret_syntax::SyntaxKind::Node as u16)
                && flags & RENDER_COMPONENT != 0
            {
                assert_eq!(words, 1);
                calls.insert(string(rom.u32_le(offset + 8).unwrap()).to_owned());
            }
            offset += 20 + (refs + words) * 4;
        }
        if !is_entry {
            offset += bindings * 20;
            continue;
        }

        assert_eq!(
            calls,
            studio_public_components(),
            "linked Studio entry calls"
        );
        let binding = |name| {
            (0..bindings)
                .map(|index| offset + index * 20)
                .find(|&entry| string(rom.u32_le(entry).unwrap()) == name)
                .unwrap_or_else(|| panic!("missing entry binding {name}"))
        };
        assert_theme_state_loads(
            dags,
            rom.u32_le(binding("@theme:apply") + 4).unwrap() as usize,
            ["palette", "density"].map(|name| rom.u16_le(binding(name) + 8).unwrap()),
        );
        return;
    }
    panic!("RegistryStudio entry missing from TemplateRom");
}

fn assert_theme_state_loads(dags: &[u8], theme_dag: usize, expected_slots: [u16; 2]) {
    let (count, ops_start) = verify_flat_expr_dag_directory(dags, BundleRole::App)
        .expect("valid expression DAG directory");
    assert!(theme_dag < count);
    let dags = SafeBytes(dags);
    let entry = 16 + theme_dag * 16;
    let offset = ops_start + dags.u32_le(entry).unwrap() as usize * 8;
    let length = usize::from(dags.u16_le(entry + 4).unwrap()) * 8;
    let (ops, rest) = dags.slice(offset, length).unwrap().as_chunks::<8>();
    assert!(rest.is_empty());
    let slots: BTreeSet<_> = ops
        .iter()
        .filter(|op| op[0] == OP_LOAD_STATE)
        .map(|op| SafeBytes(op).u16_le(2).unwrap())
        .collect();
    assert_eq!(
        slots,
        BTreeSet::from(expected_slots),
        "dynamic @theme inputs"
    );
}
