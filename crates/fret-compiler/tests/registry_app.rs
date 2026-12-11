mod support;

use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::Path,
};

use fret_compiler::{
    CompileOptions, CompileOutput, MemoryPackageFs, PackageFs, blake3_64, compile_package,
    format_source,
};
use fret_loader::{
    BundleRole, CONTROL_WRAP_FLAG_ACCEPTS_SECRET, EXTERN_FLAG_IS_OUTER_SECRET,
    EXTERN_FLAG_READONLY, FIRST_NOMINAL_TYPE_ID, NominalTypeKind, OP_LOAD_EXTERN, OP_LOAD_PARAM,
    SafeBytes, SectionKind, TAINT_OUTER_SECRET, TY_STRING_ID, verify_flat_expr_dag_directory,
};
use fret_syntax::{
    SyntaxKind,
    ast::{AstNode, Module},
};
use support::{Bundle, compile};

const APP: &str = "registries/fret-ui-app";
const ICONS: &str = "registries/fret-ui-icons";
const MODULES: &[&str] = &[
    "components/accordion.fret",
    "components/alert.fret",
    "components/avatar.fret",
    "components/badge.fret",
    "components/breadcrumb.fret",
    "components/button.fret",
    "components/button_group.fret",
    "components/calendar.fret",
    "components/card.fret",
    "components/carousel.fret",
    "components/checkbox.fret",
    "components/checkbox_group.fret",
    "components/combobox.fret",
    "components/command_palette.fret",
    "components/confirm_dialog.fret",
    "components/data_grid.fret",
    "components/data_table.fret",
    "components/date_field.fret",
    "components/date_picker.fret",
    "components/date_time_picker.fret",
    "components/dialog.fret",
    "components/edge_overlays.fret",
    "components/empty_state.fret",
    "components/field.fret",
    "components/fieldset.fret",
    "components/file_dropzone.fret",
    "components/form.fret",
    "components/kbd.fret",
    "components/menu.fret",
    "components/overlay_motion.fret",
    "components/pagination.fret",
    "components/password_input.fret",
    "components/pin_input.fret",
    "components/popover.fret",
    "components/progress.fret",
    "components/radio_group.fret",
    "components/scroll_area.fret",
    "components/search_input.fret",
    "components/segmented_control.fret",
    "components/select.fret",
    "components/separator.fret",
    "components/skeleton.fret",
    "components/slider.fret",
    "components/stepper.fret",
    "components/switch.fret",
    "components/tabs.fret",
    "components/tag.fret",
    "components/text_area.fret",
    "components/time_picker.fret",
    "components/toast.fret",
    "components/toggle.fret",
    "components/toolbar.fret",
    "components/tooltip.fret",
    "core.fret",
    "gallery.fret",
    "index.fret",
    "stories/pin_input.fret",
    "themes/comfortable.fret",
    "themes/dark.fret",
    "themes/high_contrast.fret",
    "themes/light.fret",
];

const APP_MANIFEST: &str = r#"
[package]
name = "registry_app"
version = "1.0.0"
role = "app"
entry = "src/main.fret"

[dependencies]
"@fret_ui/app" = { path = "../registries/fret-ui-app" }
"#;

const APP_SOURCE: &str = r#"@fret(1)
import "@fret_ui/app"
import { Gallery } from "@fret_ui/app/gallery.fret"
import { PinInputStory } from "@fret_ui/app/stories/pin_input.fret"

extern password: Secret<String> = "registry.password"
extern readonly choice_window: VirtualAdapter<ChoiceItem> = "registry.choices"
extern readonly table_window: VirtualAdapter<DataTableRow> = "registry.rows"
extern readonly command_window: VirtualAdapter<CommandItem> = "registry.commands"
extern command_query: String = "registry.command_query"
extern readonly command_matches: List<CommandItem> = "registry.command_matches"

const choices: List<ChoiceItem> = [{ id: 1, label: "First" }, { id: 2, label: "Second", disabled: true }, { id: 3, label: "Third" }]
const columns: List<DataTableColumn> = [{ id: 1, label: "File" }, { id: 2, label: "Format" }]
const rows: List<DataTableRow> = [{ id: 1, cells: [{ id: 1, label: "Preview.png" }, { id: 2, label: "PNG" }] }]
const date: DateFieldView = { value: "2026-12-10", separator: "/", segments: [{ key: "year", text: "2026", value: 2026, min: 1, max: 9999, step: 1, active: false }, { key: "month", text: "12", value: 12, min: 1, max: 12, step: 1, active: true }, { key: "day", text: "10", value: 10, min: 1, max: 31, step: 1, active: false }], invalid: false, error: null }
const calendar: CalendarView = { month: "2026-12", label: "December 2026", weekdays: [{ short: "Mon", full: "Monday" }, { short: "Tue", full: "Tuesday" }, { short: "Wed", full: "Wednesday" }, { short: "Thu", full: "Thursday" }, { short: "Fri", full: "Friday" }, { short: "Sat", full: "Saturday" }, { short: "Sun", full: "Sunday" }], rows: [{ key: "2026-12-07", cells: [{ date: "2026-12-10", column: 3, day: "10", label: "Thursday December 10", is_today: true, is_selected: true, is_focused: true }] }] }
const time: TimePickerView = { value: "09:30:00", text: "09:30", segments: [{ key: "hour", text: "09", value: 9, min: 0, max: 23, step: 1, active: true }, { key: "minute", text: "30", value: 30, min: 0, max: 59, step: 1, active: false }, { key: "second", text: "00", value: 0, min: 0, max: 59, step: 1, active: false }], slots: [{ time: "09:30:00", label: "09:30" }] }

export component RegistryApp(contrast: Bool = false) {
    state enabled: Bool = true
    state checked: Bool? = false
    state open: Bool = true
    state maybe_open: Bool? = true
    state selected: RowKey? = 1
    state required_choice: RowKey? = null
    state selected_text: String? = "First"
    state selected_many: List<RowKey> = [1]
    state text_value: String = "Draft"
    state autocomplete_key: RowKey = 1
    state amount: Number? = 8.0
    state level: Number = 50.0
    state range: List<Number> = [20.0, 80.0]
    state page: Int = 1
    state render_quality: String? = "Balanced"
    state menu_items: List<MenuItem> = [{ id: 1, label: "File", items: [{ id: 2, label: "Export", items: [{ id: 3, label: "Formats", items: [{ id: 4, label: "PNG", kind: "radio", group: "format", checked: true }] }] }] }, { id: 5, label: "Show grid", kind: "checkbox", checked: false }, { id: 6, separator: true }, { id: 7, label: "Actions", kind: "heading" }]
    col(w: 960dp, h: 100vh, bg: $AppTokens.surface.base, text_style: $AppTokens.font.body) @theme(apply: [contrast ? high_contrast : dark, comfortable]) {
        scroll_view(w: 100%, h: 1fr, axis: .y) {
            col(w: 100%, gap: $AppTokens.space.md, pad: $AppTokens.space.md) {
                Frame(title: "Appearance") { FramePanel() { text("Settings", selectable: false) } }
                CardFrame(title: "Card frame") { Badge(label: "Ready", tone: .Success) }
                Card(title: "Feedback") {
                    Alert(title: "Saved", description: "Changes are available", tone: .Info)
                    StatusIcon(tone: .Warning)
                    Avatar(label: "Reviewer", initials: "RV")
                    Breadcrumb(items: choices, interactive: true)
                    EmptyState(shortcut: "Ctrl+N")
                    Empty(title: "Empty list", compact: true)
                    Tag(label: "Preview")
                    Kbd(label: "Ctrl+S")
                    Skeleton(h: 24dp)
                    Separator(label: "Controls")
                }
                ButtonGroup() {
                    Button(label: "Apply", variant: .Solid) { override part trigger { when .focus_visible { outline: { width: 2px, offset: 2px, color: $AppTokens.border.focus } } } }
                    HoldButton(label: "Confirm", hold_ms: 600)
                }
                Toolbar() {
                    Button(label: "New", variant: .Ghost) as part item = trigger
                    Toggle(checked <=> enabled, label: "Edit") as part item = trigger
                }
                Form(label: "Login and preferences", show_submit: true) {
                    on submit => set open = false
                    Field(label: "Account", required: true) { fill(label_ref, description_ref, invalid) { text_input(w: 100%, value <=> text_value, labelled_by: label_ref, described_by: description_ref, aria_invalid: invalid) } }
                    InputGroup(prefix_text: "Path") { text_input(w: 1fr, value <=> text_value) }
                    Input(value <=> text_value, required: true, description: "Display name")
                    PasswordInput(value <=> password, show_submit: true) { on submit => set open = false }
                    PinInput(value <=> text_value, separator_at: 3)
                    TextArea(value <=> text_value, commit: "blur")
                    SearchInput(query <=> text_value, match_count: 2)
                    NumberField(value <=> amount, min: 1, max: 64, unit: "px")
                    Fieldset(label: "Preferences") {
                        Checkbox(checked <=> checked)
                        Switch(checked <=> enabled)
                        CheckboxGroup(items: choices, selected <=> selected_many, select_all_label: "Select all")
                        RadioGroup(items: choices, selected <=> selected)
                        SegmentedControl(items: choices, selected <=> selected)
                        ToggleGroup::<RowKey?>(items: choices, selected <=> selected)
                        ToggleGroup::<List<RowKey>>(items: choices, selected <=> selected_many, multiple: true)
                    }
                    Slider::<Number>(value <=> level, min: 25.0, max: 100.0)
                    RangeSlider(value <=> range, collision: "push")
                    Select(options: choices, value <=> required_choice, open <=> maybe_open, required: true)
                    Select(items: ["First", "Second"], value <=> selected_text)
                    Select(virtualized: true, adapter: choice_window, value <=> selected)
                    Combobox(items: choices, value <=> selected, open <=> maybe_open)
                    Combobox(virtualized: true, adapter: choice_window, value <=> selected)
                    Autocomplete(items: choices, value <=> text_value)
                    Autocomplete(items: choices, value <=> autocomplete_key)
                    TagInput(items: choices, value <=> selected_many)
                    FileDropzone(show_browse: true) { fill files { text("Preview.png", selectable: true) } }
                }
                Form() {
                    on submit => set open = false
                    fill submit { row(a11y_label: "Save") { text("Save", selectable: false) } }
                }
                ProgressBar(value: 37.0)
                Progress()
                Meter(value: 75.0, min: 0, max: 200, low: 35.0, high: 150.0, optimum: 72.0)
                Spinner(show_label: true)
                SparkBar(value: 32.0)
                CapacityMeter(value: 90.0)
                Tabs(items: [{ id: 1, label: "Overview", content: "Selected", closable: true }], selected <=> selected) {
                    on close(key) => { if key == selected { set selected = null } }
                }
                Accordion::<RowKey?>(items: [{ id: 1, label: "Details" }])
                Accordion(items: [{ id: 1, label: "Details" }], expanded: selected)
                Accordion::<RowKey?>(items: [{ id: 1, label: "Details", content: "Content" }], expanded <=> selected)
                Accordion::<List<RowKey>>(items: [{ id: 1, label: "Details" }], expanded: selected_many, multiple: true)
                Collapsible(open <=> open) { text("Details", selectable: true) }
                Carousel(page <=> page, slides: [{ id: 1, label: "First slide" }, { id: 2, label: "Second slide" }], autoplay: 2.0)
                Stepper(steps: [{ id: 1, label: "Review", completed: true }, { id: 2, label: "Submit" }], current: selected)
                Dialog(open <=> open, title: "Settings", show_cancel: true, show_confirm: true) { fill body { text("Dialog content", selectable: true) } }
                Dialog(open <=> open, presentation: .Embedded)
                ConfirmDialog(open <=> open, destructive: true, confirm_hold_ms: 600)
                AlertDialog(open <=> open)
                Sheet(open <=> open) { text("Sheet content", selectable: true) }
                Drawer(open <=> open) { text("Drawer content", selectable: true) }
                Popover(open <=> open, title: "Details") { fill body { text("Popover content", selectable: true) } }
                Tooltip(message: "Keyboard help")
                HoverCard(description: "Preview details") { text("More information", selectable: true) }
                Menu(items: menu_items, selected: selected, open <=> maybe_open) {
                    on select(key) => set selected = key
                    on check_request(request) => set enabled = request.checked
                }
                Submenu(item: menu_items[0], selected: selected)
                ContextMenu(items: menu_items) { fill { text("Context target", selectable: false) } }
                CommandPalette()
                CommandPalette(query <=> text_value, open <=> open, show_trigger: false, items: [{ id: 1, label: "Open settings" }])
                CommandPalette(query <=> text_value, open <=> open, virtualized: true, adapter: command_window)
                CommandPalette(query <=> command_query, matches: command_matches) {
                    fill results(_, matches) {
                        for item in matches key item.id {
                            row(item_key: item.id, a11y_label: item.label) as part option {
                                on click => set selected = item.id
                                text(item.label, selectable: false) as part option_label
                            }
                        }
                    }
                }
                ToastViewport(expanded <=> enabled)
                Toast(open: open, presentation: "floating", show_dismiss: true)
                UndoToast(remaining: 0.6)
                ScrollArea(h: 200dp) { text("Scrollable content", selectable: true) }
                DataTable(columns: columns, rows: rows, selected: selected)
                DataTable(columns: columns, adapter: table_window) { fill cell(row) { text(f"{row.id}", selectable: true) } }
                DataGrid(selection <=> selected) { fill tile { frame(w: 92dp, h: 54dp, skin: GridTileSkin, item_key: 1) as part tile { text("Preview", selectable: false) } } }
                Pagination(page <=> page, page_count: 9)
                Calendar(view: calendar)
                CalendarBody(view: calendar)
                DateField(view: date)
                DateSegments(view: date)
                DatePicker(view: { open: true, draft: "2026-12-10", invalid: false, error: null, value: "2026-12-10" }, calendar_view: calendar)
                TimePicker(view: time, show_slots: true)
                TimeSegments(view: time)
                DateTimePicker(view: { value: "2026-12-10T09:30:00", draft: null, date: date, time: time, calendar: calendar, invalid: false, error: null })
                Gallery(selected_render_quality <=> render_quality, h: 640dp)
                PinInputStory(w: 100%, h: 360dp)
            }
        }
    }
}
"#;

fn repo() -> &'static Path {
    Path::new(concat!(env!("CARGO_MANIFEST_DIR"), "/../.."))
}

fn files_under(dir: &Path) -> impl Iterator<Item = fs::DirEntry> {
    fs::read_dir(dir)
        .unwrap_or_else(|error| panic!("failed to read {}: {error}", dir.display()))
        .map(|entry| entry.expect("directory entry"))
}

fn collect_files(dir: &Path, paths: &mut Vec<String>) {
    for entry in files_under(dir) {
        let path = entry.path();
        if entry.file_type().expect("entry type").is_dir() {
            collect_files(&path, paths);
        } else {
            paths.push(
                path.strip_prefix(repo())
                    .expect("repository-relative path")
                    .to_str()
                    .expect("UTF-8 registry path")
                    .replace('\\', "/"),
            );
        }
    }
}

fn registry_fs() -> MemoryPackageFs {
    let mut package_fs = MemoryPackageFs::new();
    for package in [APP, ICONS] {
        let mut paths = Vec::new();
        collect_files(&repo().join(package), &mut paths);
        for path in paths {
            let bytes = fs::read(repo().join(&path))
                .unwrap_or_else(|error| panic!("failed to read {path}: {error}"));
            package_fs.insert_bytes(path, bytes);
        }
    }
    package_fs
}

fn app_modules() -> Vec<String> {
    let mut modules = Vec::new();
    collect_files(&repo().join(APP), &mut modules);
    modules.retain(|path| path.ends_with(".fret"));
    modules.sort();
    modules
}

#[test]
fn app_inventory_exports_and_format_are_canonical() {
    let modules = app_modules();
    assert_eq!(MODULES.len(), 61);
    assert_eq!(
        modules,
        MODULES
            .iter()
            .map(|module| format!("{APP}/src/{module}"))
            .collect::<Vec<_>>()
    );

    let manifest: toml::Table = fs::read_to_string(repo().join(APP).join("fret.toml"))
        .expect("App manifest")
        .parse()
        .expect("valid TOML");
    let exports = manifest["exports"].as_table().expect("App exports");
    let mut expected = MODULES
        .iter()
        .map(|module| (format!("./{module}"), format!("src/{module}")))
        .collect::<BTreeMap<_, _>>();
    expected.insert(".".into(), "src/index.fret".into());
    assert_eq!(exports.len(), expected.len());
    for (export, path) in expected {
        assert_eq!(exports[&export].as_str(), Some(path.as_str()), "{export}");
    }

    assert_eq!(
        manifest["dependencies"]["@fret_ui/icons"]["path"].as_str(),
        Some("../fret-ui-icons")
    );

    for path in modules {
        let source = fs::read_to_string(repo().join(&path)).expect("UTF-8 App module");
        assert!(source.starts_with("@fret(1)\n"), "{path}");
        for legacy in [
            "@tokens",
            "$(",
            "style (",
            "layer base",
            "template ",
            "shrink: 0",
            "flex-direction",
        ] {
            assert!(!source.contains(legacy), "legacy `{legacy}` in {path}");
        }
        let lowercase = source.to_lowercase();
        assert!(
            !lowercase.contains(concat!("om", "ega"))
                && !lowercase.match_indices("route").any(|(index, word)| {
                    lowercase[index + word.len()..]
                        .trim_start()
                        .starts_with('\u{03c9}')
                }),
            "retired route name in {path}"
        );
        let formatted = format_source(&source)
            .unwrap_or_else(|error| panic!("failed to format {path}: {error}"));
        assert_eq!(formatted, source, "{path}");
    }
}

#[test]
fn app_library_compiles_cleanly() {
    let package_fs = registry_fs();
    assert!(package_fs.read_utf8(&format!("{APP}/fret.toml")).is_some());
    let library = compile_package(&package_fs, APP, None, &CompileOptions::default());
    assert!(library.diagnostics.is_empty(), "{:#?}", library.diagnostics);
    assert!(library.fretb.is_none());
}

fn compile_app(source: &str) -> CompileOutput {
    let mut package_fs = registry_fs();
    package_fs.insert_text("registry_app/fret.toml", APP_MANIFEST);
    package_fs.insert_text("registry_app/src/main.fret", source);
    let app = compile(&package_fs, "registry_app", None);
    assert!(app.diagnostics.is_empty(), "{:#?}", app.diagnostics);
    app
}

fn verify_app(app: &CompileOutput) -> Bundle<'_> {
    let snapshot = app.abi_snapshot.as_ref().expect("App ABI snapshot");
    let bundle = Bundle::verify(
        app.fretb.as_deref().expect("linked App .fretb"),
        BundleRole::App,
        Some(snapshot.host_schema_hash),
    );
    assert_eq!(bundle.header.presentation_hash, snapshot.presentation_hash);
    bundle
}

#[test]
fn app_root_import_excludes_gallery_host_bindings() {
    let app = compile_app(
        r#"@fret(1)
import { Button } from "@fret_ui/app"

extern readonly enabled: Bool = "registry.enabled"
action apply() = "registry.apply"

export component RegistryApp() {
    Button(disabled: !enabled) { on activate => emit apply() }
}
"#,
    );
    let bus = verify_app(&app).host_bus();
    assert_eq!(bus.header.extern_count, 1);
    assert_eq!(bus.header.action_count, 1);
    assert_eq!(
        bus.extern_slot(0).unwrap().key_hash,
        blake3_64(b"registry.enabled")
    );
    assert_eq!(
        bus.action(0).unwrap().key_hash,
        blake3_64(b"registry.apply")
    );
}

#[test]
fn linked_app_compiles_all_exports_and_preserves_secret_binding() {
    let app = compile_app(APP_SOURCE);
    let bundle = verify_app(&app);
    let bus = bundle.host_bus();
    let password = (0..bus.header.extern_count as usize)
        .filter_map(|index| bus.extern_slot(index))
        .find(|slot| slot.key_hash == blake3_64(b"registry.password"))
        .expect("PasswordInput host binding");
    assert_eq!(
        password.flags & (EXTERN_FLAG_IS_OUTER_SECRET | EXTERN_FLAG_READONLY),
        EXTERN_FLAG_IS_OUTER_SECRET
    );
    let text_input = (0..bus.header.control_wrap_count as usize)
        .filter_map(|index| bus.control_wrap(index))
        .find(|wrap| wrap.controller_tag_hash == blake3_64(b"headless::TextInput"))
        .expect("secret text input controller");
    assert_ne!(text_input.flags & CONTROL_WRAP_FLAG_ACCEPTS_SECRET, 0);
    for tag in [
        "headless::DataTable",
        "headless::DataGrid",
        "headless::DatePicker",
    ] {
        let hash = blake3_64(tag.as_bytes());
        assert!(
            (0..bus.header.control_wrap_count as usize)
                .filter_map(|index| bus.control_wrap(index))
                .any(|wrap| wrap.controller_tag_hash == hash),
            "missing Kit controller {tag}"
        );
    }

    let rom = TemplateRom::decode(&bundle);
    let root = rom
        .owners
        .values()
        .find(|owner| owner.name == "RegistryApp")
        .unwrap();
    assert_all_exports_instantiated(&rom, root);
    assert_password_editor_binding(&bundle, &rom, root, password.slot_id);
}

const COMPONENT_CALL: u16 = 1 << 0;
const SECRET_TEXT_LOCK: u16 = (1 << 2) | (1 << 3) | (1 << 4) | (1 << 12) | (1 << 13);

struct TemplateRom<'a> {
    strings: SafeBytes<'a>,
    owners: BTreeMap<u32, Template<'a>>,
}

struct Template<'a> {
    id: u16,
    name: &'a str,
    records: Vec<SafeBytes<'a>>,
    bindings: &'a [[u8; 20]],
}

fn rom_string(pool: SafeBytes<'_>, id: u32) -> Option<&str> {
    let count = pool.u32_le(0)?;
    if id >= count {
        return None;
    }
    let entry = 32 + id as usize * 8;
    let offset = pool.u32_le(entry)? as usize;
    let len = pool.u32_le(entry + 4)? as usize;
    std::str::from_utf8(pool.slice(32 + count as usize * 8 + offset, len)?).ok()
}

impl<'a> TemplateRom<'a> {
    fn decode(bundle: &Bundle<'a>) -> Self {
        let strings = SafeBytes(bundle.require_section(SectionKind::StringAndSymPool));
        let raw = SafeBytes(bundle.require_section(SectionKind::TemplateRom));
        let mut offset = 16;
        let mut owners = BTreeMap::new();
        for _ in 0..raw.u32_le(0).unwrap() {
            let id = raw.u16_le(offset).unwrap();
            let name = rom_string(strings, raw.u32_le(offset + 4).unwrap()).unwrap();
            let bindings = raw.u32_le(offset + 8).unwrap() as usize;
            let nodes = raw.u32_le(offset + 12).unwrap() as usize;
            offset += 16;
            let records = (0..nodes)
                .map(|_| {
                    let refs = usize::from(raw.u16_le(offset + 2).unwrap());
                    let words = usize::from(raw.u16_le(offset + 18).unwrap());
                    let len = 20 + (refs + words) * 4;
                    let record = SafeBytes(raw.slice(offset, len).unwrap());
                    offset += len;
                    record
                })
                .collect();
            let len = bindings * 20;
            let bindings = raw.slice(offset, len).unwrap().as_chunks::<20>().0;
            offset += len;
            assert!(
                owners
                    .insert(
                        u32::from(id),
                        Template {
                            id,
                            name,
                            records,
                            bindings
                        }
                    )
                    .is_none()
            );
        }
        Self { strings, owners }
    }

    fn name(&self, record: SafeBytes<'_>) -> Option<&'a str> {
        rom_string(self.strings, record.u32_le(8).unwrap())
    }
}

impl<'a> Template<'a> {
    fn children(&self, parent: usize) -> impl Iterator<Item = usize> + '_ {
        let end = parent + self.records[parent].u32_le(4).unwrap() as usize;
        let mut next = parent + 1;
        std::iter::from_fn(move || {
            if next >= end {
                return None;
            }
            let child = next;
            next += self.records[child].u32_le(4).unwrap() as usize;
            Some(child)
        })
    }

    fn node(&self, rom: &TemplateRom<'_>, name: &str) -> usize {
        self.records
            .iter()
            .position(|&record| {
                record.u16_le(0) == Some(SyntaxKind::Node as u16) && rom.name(record) == Some(name)
            })
            .unwrap_or_else(|| panic!("missing {name} in {}", self.name))
    }

    fn child(&self, parent: usize, kind: SyntaxKind) -> usize {
        self.children(parent)
            .find(|&id| self.records[id].u16_le(0) == Some(kind as u16))
            .unwrap_or_else(|| panic!("missing child {kind:?} in {}", self.name))
    }

    fn actual(&self, rom: &TemplateRom<'_>, node: usize, name: &str) -> usize {
        self.children(self.child(node, SyntaxKind::Actuals))
            .find(|&id| rom.name(self.records[id]) == Some(name))
            .unwrap_or_else(|| panic!("missing actual {name} in {}", self.name))
    }

    fn expression_binding(&self, record: usize) -> SafeBytes<'a> {
        let record = self.records[record];
        assert_eq!(record.u16_le(2), Some(1), "expected one expression");
        SafeBytes(&self.bindings[record.u32_le(20).unwrap() as usize])
    }

    fn value_binding(&self, rom: &TemplateRom<'_>, node: usize, source: &str) -> SafeBytes<'a> {
        let value = self.actual(rom, node, "value");
        let binding = self.child(value, SyntaxKind::Binding);
        assert_eq!(
            self.records[binding].u16_le(16).unwrap() & 0b11,
            2,
            "value must be writable"
        );
        let writable = self.child(binding, SyntaxKind::Writable);
        assert_eq!(rom.name(self.records[writable]), Some(source));
        let binding = self.expression_binding(value);
        assert_eq!(
            rom_string(rom.strings, binding.u32_le(0).unwrap()),
            Some("value")
        );
        binding
    }

    fn param(&self, rom: &TemplateRom<'_>, name: &str) -> (usize, u16) {
        let params = self.child(0, SyntaxKind::CompParams);
        let (ordinal, record) = self
            .children(params)
            .filter(|&id| {
                let record = self.records[id];
                record.u16_le(0) == Some(SyntaxKind::Param as u16)
                    && record.u16_le(16).unwrap() & 0b11 != 3
            })
            .enumerate()
            .find(|&(_, id)| rom.name(self.records[id]) == Some(name))
            .unwrap_or_else(|| panic!("missing parameter {name} in {}", self.name));
        (record, u16::try_from(ordinal).unwrap())
    }

    fn value_param_slot(&self, rom: &TemplateRom<'_>, label_slot: u16) -> u16 {
        let (record, value) = self.param(rom, "value");
        let (_, label) = self.param(rom, "label");
        assert_eq!(
            self.records[record].u16_le(16).unwrap() & 0b11,
            2,
            "required inout value"
        );
        // Component parameters occupy consecutive slots in declaration order.
        label_slot.checked_sub(label).unwrap() + value
    }
}

fn call_target(record: SafeBytes<'_>) -> Option<u32> {
    if record.u16_le(0) == Some(SyntaxKind::Node as u16)
        && record.u16_le(16).unwrap() & COMPONENT_CALL != 0
    {
        assert_eq!(record.u16_le(18), Some(1));
        return record.u32_le(20 + usize::from(record.u16_le(2).unwrap()) * 4);
    }
    None
}

fn assert_all_exports_instantiated(rom: &TemplateRom<'_>, root: &Template<'_>) {
    let mut exports = BTreeMap::new();
    for path in app_modules() {
        let source = fs::read_to_string(repo().join(&path)).unwrap();
        let parse = fret_syntax::parse(&source);
        assert!(parse.is_ok(), "{path}: {:?}", parse.diagnostics());
        let module = Module::cast(parse.root()).unwrap();
        for component in module.components().filter(|component| {
            component
                .visibility()
                .is_some_and(|visibility| !visibility.is_package())
        }) {
            let name = component
                .name()
                .unwrap()
                .segments()
                .next()
                .unwrap()
                .text()
                .to_owned();
            assert!(
                exports.insert(name, path.clone()).is_none(),
                "duplicate public component in {path}"
            );
        }
    }

    let mut visited = BTreeSet::new();
    let mut instantiated = BTreeSet::new();
    let mut pending = root
        .records
        .iter()
        .copied()
        .filter_map(call_target)
        .collect::<Vec<_>>();
    while let Some(target) = pending.pop() {
        if visited.insert(target) {
            let template = &rom.owners[&target];
            instantiated.insert(template.name);
            pending.extend(template.records.iter().copied().filter_map(call_target));
        }
    }
    exports.retain(|name, _| !instantiated.contains(name.as_str()));
    assert!(
        exports.is_empty(),
        "exports missing from linked fixture: {exports:?}"
    );
}

fn assert_password_editor_binding(
    bundle: &Bundle<'_>,
    rom: &TemplateRom<'_>,
    root: &Template<'_>,
    password_slot: u32,
) {
    let password = root.node(rom, "PasswordInput");
    let input = &rom.owners[&call_target(root.records[password]).unwrap()];
    assert_eq!(input.name, "PasswordInput");
    let editor = input.node(rom, "PasswordEditor");
    let wrapper = &rom.owners[&call_target(input.records[editor]).unwrap()];
    assert_eq!(wrapper.name, "PasswordEditor");
    assert!(wrapper.records.iter().any(|&record| {
        record.u16_le(0) == Some(SyntaxKind::WrapsClause as u16)
            && rom.name(record) == Some("headless::TextInput")
    }));
    let text = wrapper.node(rom, "text_input");
    assert_eq!(
        wrapper.records[text].u16_le(16).unwrap() & SECRET_TEXT_LOCK,
        SECRET_TEXT_LOCK
    );

    let host = root.value_binding(rom, password, "password");
    let component = input.value_binding(rom, editor, "value");
    let text_value = wrapper.value_binding(rom, text, "value");
    let secret = host.u16_le(10).unwrap();
    let types = SafeBytes(bundle.require_section(SectionKind::TypeAndSchemaTable));
    let type_offset = 16 + usize::from(secret.checked_sub(FIRST_NOMINAL_TYPE_ID).unwrap()) * 12;
    assert_eq!(
        types.u8_at(type_offset),
        Some(NominalTypeKind::SecretWrap as u8)
    );
    assert_eq!(types.u16_le(type_offset + 8), Some(1));
    let children = 16 + types.u32_le(0).unwrap() as usize * 12;
    let inner = children + types.u32_le(type_offset + 4).unwrap() as usize * 2;
    assert_eq!(types.u16_le(inner), Some(TY_STRING_ID));

    let dag = SafeBytes(bundle.require_section(SectionKind::FlatExprDag));
    let (count, ops) = verify_flat_expr_dag_directory(dag.0, bundle.header.role).unwrap();
    let load_slot = |owner: &Template<'_>, binding: SafeBytes<'_>, opcode| {
        let index = binding.u32_le(4).unwrap() as usize;
        assert!(index < count);
        let desc = SafeBytes(dag.slice(16 + index * 16, 16).unwrap());
        assert_eq!(
            desc.u16_le(4),
            Some(1),
            "value DAG must load directly from its source"
        );
        assert_eq!(desc.u16_le(6), binding.u16_le(10));
        assert_eq!(desc.u8_at(8), binding.u8_at(12));
        assert_eq!(desc.u16_le(10), Some(owner.id));
        let op = SafeBytes(
            dag.slice(ops + desc.u32_le(0).unwrap() as usize * 8, 8)
                .unwrap(),
        );
        assert_eq!(op.u8_at(0), Some(opcode));
        op.u16_le(2).unwrap()
    };
    for binding in [host, component, text_value] {
        assert_eq!(binding.u16_le(10), Some(secret));
        assert_eq!(binding.u8_at(12), Some(TAINT_OUTER_SECRET));
    }
    assert_eq!(
        u32::from(load_slot(root, host, OP_LOAD_EXTERN)),
        password_slot
    );

    let (label, _) = input.param(rom, "label");
    let label_default = input.expression_binding(label);
    assert_eq!(
        rom_string(rom.strings, label_default.u32_le(0).unwrap()),
        Some("label")
    );
    let label_slot = label_default.u16_le(8).unwrap();
    assert_eq!(
        load_slot(input, component, OP_LOAD_PARAM),
        input.value_param_slot(rom, label_slot)
    );

    let editor_label = wrapper.expression_binding(wrapper.actual(rom, text, "a11y_label"));
    let label_slot = load_slot(wrapper, editor_label, OP_LOAD_PARAM);
    assert_eq!(
        load_slot(wrapper, text_value, OP_LOAD_PARAM),
        wrapper.value_param_slot(rom, label_slot)
    );
}
