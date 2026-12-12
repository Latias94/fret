use std::{
    collections::BTreeMap,
    iter::successors,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use fret_base::{ControlId, PartId};
use fret_core::input::{DropTarget, DropZone, ShortcutPlatform};
use fret_core::semantics::{SemanticActionRequest, SemanticsActions, SemanticsRole};
use fret_core::text::TextLayoutCache;
use fret_core::{
    ActionId, CommandAvailability, CommandContext, CommandDescriptor, InputResponse, NodeId,
    SeatId, UiAction, UiTree, UiValue,
};
use fret_data::{
    DataStore, FieldKind, PathId, UiBlueprint, UiReflect,
    frame::PublishedAction,
    patch::{EnvironmentScope, MountOptions, MountedBlueprint},
    reflect::SmolStr,
    runtime::FretBundle,
};
use fret_host::session::{ClipboardService, HostedSurface};
use fret_inspector::{
    InspectorController,
    asset::{
        ASSET_DRAG, AssetAssignment, AssetCatalog, AssetId, AssetInfo, AssetPicker,
        AssetPickerConfig,
    },
};

use super::{HistoryDirection, Result, find, mount_surface, set_label, set_value};
use super::{
    inspector::compile_skin,
    model::{DOCUMENT, Document, MESH, PREVIEW_OBJECT},
};

pub(super) const STAGE: AssetId = AssetId(701);
pub(super) const OPTICS: AssetId = AssetId(502);
pub(super) const PROXY_MESH: AssetId = AssetId(903);

pub(super) struct Studio {
    pub catalog: AssetCatalog,
    context_panel: NodeId,
    menu_scope: NodeId,
    can_undo: Arc<AtomicBool>,
    icons: CommandIcons,
}

pub(super) type CommandIcons = BTreeMap<&'static str, u64>;

#[derive(Clone, Copy)]
struct Command {
    name: &'static str,
    label: &'static str,
    shortcut: &'static str,
    icon: &'static str,
}

const SAVE: Command = Command::new("editor.mark_saved", "Set save point", "", "");
const FLOAT: Command = Command::new(
    "editor.show_preview",
    "Float Preview",
    "",
    "panel_right.svg",
);
const UNDO: Command = Command::new("editor.undo", "Undo", "Primary+Z", "undo.svg");
const REDO: Command = Command::new("editor.redo", "Redo", "Primary+Shift+Z", "redo.svg");
const CONSOLE: Command = Command::new("editor.show_console", "Log Console", "", "terminal.svg");
const RESET_CAMERA: Command =
    Command::new("editor.reset_camera", "Reset camera", "", "rotate_ccw.svg");
const INSPECT: Command = Command::new("editor.visual_inspector", "Inspect UI", "", "inspect.svg");
const HELP: Command = Command::new("editor.help", "Editor controls", "", "");
const RENAME: Command = Command::new("editor.rename", "Rename", "F2", "edit.svg");
const DELETE: Command = Command::new("editor.delete", "Delete", "Delete", "trash.svg");
const COPY_ASSET: Command = Command::new("editor.copy_asset", "Copy asset name", "", "copy.svg");
const COPY_FIELD: Command = Command::new("editor.copy_field", "Copy property name", "", "copy.svg");
const SNAP: Command = Command::new("editor.toggle_snap", "Snap orbit to 15°", "", "");
const COMMANDS: [Command; 13] = [
    SAVE,
    FLOAT,
    UNDO,
    REDO,
    CONSOLE,
    RESET_CAMERA,
    INSPECT,
    HELP,
    RENAME,
    DELETE,
    COPY_ASSET,
    COPY_FIELD,
    SNAP,
];
const TOOLBAR_COMMANDS: [(Command, &str); 4] = [
    (UNDO, "editor.undo_disabled"),
    (INSPECT, "editor.inspect_disabled"),
    (FLOAT, "editor.float_preview_disabled"),
    (RESET_CAMERA, "editor.reset_camera_disabled"),
];

impl Command {
    const fn new(
        name: &'static str,
        label: &'static str,
        shortcut: &'static str,
        icon: &'static str,
    ) -> Self {
        Self {
            name,
            label,
            shortcut,
            icon,
        }
    }

    fn fields(
        self,
        id: ActionId,
        disabled: bool,
        checked: Option<bool>,
        primary: &str,
        icons: &CommandIcons,
    ) -> [(&'static str, UiValue); 6] {
        [
            ("id", u64::from(id.0).into()),
            ("label", self.label.into()),
            (
                "shortcut",
                if self.shortcut.is_empty() {
                    UiValue::Null
                } else {
                    self.shortcut.replace("Primary", primary).as_str().into()
                },
            ),
            ("disabled", UiValue::Bool(disabled)),
            ("checked", checked.map_or(UiValue::Null, UiValue::Bool)),
            (
                "icon",
                icons
                    .get(self.icon)
                    .copied()
                    .map_or(UiValue::Null, UiValue::U64),
            ),
        ]
    }
}

impl Studio {
    pub fn seed(store: &mut DataStore, blueprint: &UiBlueprint) -> Result<CommandIcons> {
        for command in COMMANDS {
            store.action_interner_mut().intern(command.name);
        }
        let module = blueprint.clone().compile(fret_base::CONTROL_TAGS)?;
        let bundle = FretBundle::from_fretb(
            module.fretb_bytes().ok_or("Editor package has no bundle")?,
            &Default::default(),
        )?;
        let icons: CommandIcons = (0..bundle.asset_count())
            .filter_map(|id| {
                let path = bundle.string(bundle.asset(id)?.path_id)?;
                let filename = path.rsplit('/').next()?;
                COMMANDS
                    .iter()
                    .find(|command| command.icon == filename)
                    .map(|command| (command.icon, u64::from(id)))
            })
            .collect();
        for (path, value) in [
            ("editor.context_open", UiValue::Bool(false)),
            ("editor.rename_open", UiValue::Bool(false)),
            ("editor.sv_material", UiValue::I64(0)),
            ("editor.context_point", context_point([0.0; 2])),
            ("editor.context_items", list([])),
            ("editor.active_asset", UiValue::Null),
            ("editor.grid_selection", list([])),
            ("editor.status", "Scene ready".into()),
            ("editor.asset_kind", UiValue::I64(i64::from(ASSET_DRAG.0))),
        ] {
            set_value(store, path, value);
        }
        set_asset_folder(store, "all");
        let tools = toolbar_rows(store, &icons, ShortcutPlatform::default(), |_| false);
        let menus = menu_bar(store, &icons, false, ShortcutPlatform::default(), |_| {
            CommandAvailability::Enabled
        });
        set_value(store, "editor.workbench_tools", tools);
        set_value(store, "editor.menus", menus);
        Ok(icons)
    }

    pub fn new(ui: &mut HostedSurface, document: &Document, icons: CommandIcons) -> Result<Self> {
        let can_undo = Arc::new(AtomicBool::new(document.history.undo_len() != 0));
        for command in COMMANDS {
            let action = ui.store.action_interner_mut().intern(command.name);
            let descriptor = CommandDescriptor::new(action, command.label);
            let role = match command.name {
                "editor.rename" | "editor.delete" => Some(SemanticsRole::TreeItem),
                "editor.copy_asset" => Some(SemanticsRole::Button),
                _ => None,
            };
            let descriptor = match role {
                Some(role) => descriptor.with_enablement(move |tree, context, _| {
                    find_role(tree, context.target(), role).is_some()
                }),
                None if command.name == COPY_FIELD.name => {
                    descriptor.with_enablement(|tree, context, _| {
                        property_name(tree, context.target()).is_some()
                    })
                }
                None => descriptor,
            };
            let descriptor = match command.name {
                "editor.rename" | "editor.delete" => {
                    descriptor.with_argument_resolver(move |tree, context| {
                        let row = find_role(tree, context.target(), SemanticsRole::TreeItem)?;
                        let key = fret_base::RowKey::from_focus_key(tree.key(row)?)?.to_value();
                        Some(if command.name == DELETE.name {
                            list([key])
                        } else {
                            key
                        })
                    })
                }
                "editor.undo" => {
                    let can_undo = Arc::clone(&can_undo);
                    descriptor.with_availability(move |_, _, _| {
                        if can_undo.load(Ordering::Relaxed) {
                            CommandAvailability::Enabled
                        } else {
                            CommandAvailability::Disabled {
                                reason: Some("editor.history.empty".into()),
                            }
                        }
                    })
                }
                _ => descriptor,
            };
            ui.tree.commands_mut().register(descriptor);
        }
        let studio = Self {
            catalog: AssetCatalog::new(project_assets())?,
            context_panel: find(ui, "context_panel")?,
            menu_scope: find(ui, "menu_bar")?,
            can_undo,
            icons,
        };
        studio.refresh_menu_bar(ui, false);
        studio.refresh_toolbar(ui);
        Ok(studio)
    }

    pub fn update_history_availability(&self, undo_count: usize) {
        self.can_undo.store(undo_count != 0, Ordering::Relaxed);
    }

    pub fn refresh_toolbar(&self, ui: &mut HostedSurface) {
        let Some(context) = toolbar_context(ui, SeatId::PRIMARY) else {
            return;
        };
        let mut disabled = [false; TOOLBAR_COMMANDS.len()];
        for ((command, path), disabled) in TOOLBAR_COMMANDS.into_iter().zip(&mut disabled) {
            *disabled = action_id(ui, command.name).is_none_or(|action| {
                ui.tree.evaluate_command(action, &context, None) != CommandAvailability::Enabled
            });
            set_value(&mut ui.store, path, (*disabled).into());
        }
        let mut disabled = disabled.into_iter();
        let tools = toolbar_rows(&ui.store, &self.icons, ui.tree.shortcut_platform(), |_| {
            disabled.next().unwrap_or(false)
        });
        set_value(&mut ui.store, "editor.workbench_tools", tools);
    }

    pub fn refresh_menu_bar(&self, ui: &mut HostedSurface, snap: bool) {
        let panel = ui
            .tree
            .surface_layers(ui.root)
            .rfind(|layer| {
                ui.tree.eligibility(layer.root).is_focus_eligible()
                    && successors(Some(layer.root), |&node| ui.tree.parent(node))
                        .any(|node| node == self.menu_scope)
            })
            .map(|layer| layer.root);
        let opening = panel
            .and_then(|panel| {
                ui.tree
                    .layer_command_context(panel, SeatId::PRIMARY)
                    .cloned()
            })
            .or_else(|| {
                ui.tree
                    .capture_command_context(ui.root, SeatId::PRIMARY, None)
                    .map(Arc::new)
            });
        let menus = menu_bar(
            &ui.store,
            &self.icons,
            snap,
            ui.tree.shortcut_platform(),
            |command| {
                let Some(action) = action_id(ui, command.name) else {
                    return CommandAvailability::Hidden;
                };
                let Some(context) = opening.as_deref() else {
                    return CommandAvailability::Disabled { reason: None };
                };
                if let Some(panel) = panel {
                    ui.tree
                        .evaluate_overlay_command(panel, action, context, None)
                } else {
                    ui.tree.evaluate_command(action, context, None)
                }
            },
        );
        set_value(&mut ui.store, "editor.menus", menus);
    }

    pub fn handle_action(
        &mut self,
        ui: &mut HostedSurface,
        action: &UiAction,
        clipboard: &mut ClipboardService,
        document: &Document,
    ) -> Result<bool> {
        let UiAction::Trigger {
            action,
            payload,
            source_kind,
            seat,
            point,
            command_context,
            ..
        } = action
        else {
            return Ok(false);
        };
        let arg = payload.as_ref().and_then(UiValue::as_str);
        let key = payload.as_ref().and_then(UiValue::as_u64);
        let command = key.and_then(|key| u32::try_from(key).ok()).map(ActionId);
        match ui.store.action_interner().resolve(*action) {
            Some("editor.context") => {
                let Some((context, point)) = command_context.as_ref().zip(*point) else {
                    return Ok(true);
                };
                let commands = match arg {
                    Some("outliner") => &[RENAME, DELETE][..],
                    Some("assets") => &[COPY_ASSET][..],
                    Some("properties") => &[COPY_FIELD, UNDO][..],
                    _ => return Ok(true),
                };
                let primary = primary_shortcut_label(ui.tree.shortcut_platform());
                let mut items = Vec::new();
                for command in commands.iter().copied() {
                    let Some(action) = action_id(ui, command.name) else {
                        continue;
                    };
                    let availability = ui.tree.evaluate_command(action, context, None);
                    if availability == CommandAvailability::Hidden {
                        continue;
                    }
                    if !items.is_empty() {
                        items.push(menu_entry(
                            [
                                ("id", (u64::MAX - items.len() as u64).into()),
                                ("label", "".into()),
                                ("shortcut", UiValue::Null),
                                ("disabled", false.into()),
                                ("checked", UiValue::Null),
                                ("icon", UiValue::Null),
                            ],
                            true,
                        ));
                    }
                    let enabled = availability == CommandAvailability::Enabled;
                    items.push(menu_entry(
                        command.fields(action, !enabled, None, primary, &self.icons),
                        false,
                    ));
                }
                if !ui
                    .tree
                    .set_next_layer_command_context(self.context_panel, Arc::clone(context))
                {
                    return Ok(true);
                }
                set_value(&mut ui.store, "editor.context_items", list(items));
                set_value(&mut ui.store, "editor.context_point", context_point(point));
                set_value(&mut ui.store, "editor.context_open", UiValue::Bool(true));
            }
            Some("editor.context_close") => {
                set_value(&mut ui.store, "editor.context_open", UiValue::Bool(false));
            }
            Some("editor.context_command") => {
                if let Some((id, context)) = command.zip(command_context.as_deref())
                    && ui.tree.execute_overlay_command(
                        self.context_panel,
                        id,
                        context,
                        None,
                        *source_kind,
                    )
                {
                    set_value(&mut ui.store, "editor.context_open", UiValue::Bool(false));
                }
            }
            Some("editor.menu_command") => {
                // Base closes the menu before delivery, expiring the layer's opening context.
                if let Some((id, context)) = command.zip(command_context.as_deref())
                    && context.surface_origin() == ui.surface_origin()
                    && let Some(context) =
                        ui.tree
                            .capture_command_context(ui.root, *seat, Some(context.target()))
                {
                    let _ = ui.tree.execute_command(id, &context, None, *source_kind);
                }
            }
            Some("editor.toolbar_command") => {
                self.update_history_availability(document.history.undo_len());
                if let Some(id) = command
                    && let Some(context) = toolbar_context(ui, *seat)
                {
                    let _ = ui.tree.execute_command(id, &context, None, *source_kind);
                }
            }
            Some("editor.copy_field") => {
                if let Some(name) = command_context
                    .as_ref()
                    .and_then(|context| property_name(&ui.tree, context.target()))
                {
                    clipboard.set_text(&name)?;
                }
            }
            Some("editor.copy_asset") => {
                if let Some(name) = command_context
                    .as_ref()
                    .and_then(|context| {
                        find_role(&ui.tree, context.target(), SemanticsRole::Button)
                    })
                    .and_then(|node| ui.tree.authored_semantics(node)?.label.clone())
                {
                    clipboard.set_text(name.as_str())?;
                }
            }
            Some("editor.asset_folder") => {
                if let Some(folder) = key
                    .and_then(|key| usize::try_from(key).ok())
                    .and_then(|index| ASSET_FOLDERS.get(index))
                {
                    set_asset_folder(&mut ui.store, folder);
                }
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}

fn toolbar_context(ui: &HostedSurface, seat: SeatId) -> Option<CommandContext> {
    ui.tree
        .capture_command_context(ui.root, seat, Some(ui.root))
}

fn action_id(ui: &HostedSurface, name: &str) -> Option<ActionId> {
    let action = ui.store.action_interner().lookup(name)?;
    ui.tree.commands().get(action).map(|_| action)
}

fn find_role(tree: &UiTree, node: NodeId, role: SemanticsRole) -> Option<NodeId> {
    successors(Some(node), |&node| tree.parent(node)).find(|&node| {
        tree.authored_semantics(node)
            .is_some_and(|semantics| semantics.role == role)
    })
}

fn property_name(tree: &UiTree, node: NodeId) -> Option<String> {
    let row = successors(Some(node), |&node| tree.parent(node))
        .find(|&node| tree.key(node) == Some("property"))?;
    let column = tree.find_by_key(row, "label-column")?;
    Some(tree.authored_semantics(column)?.label.as_ref()?.to_string())
}

fn primary_shortcut_label(platform: ShortcutPlatform) -> &'static str {
    match platform {
        ShortcutPlatform::MacOs => "⌘",
        ShortcutPlatform::Control => "Ctrl",
    }
}

fn menu_bar(
    store: &DataStore,
    icons: &CommandIcons,
    snap: bool,
    platform: ShortcutPlatform,
    mut availability: impl FnMut(Command) -> CommandAvailability,
) -> UiValue {
    let primary = primary_shortcut_label(platform);
    list(
        [
            (1_u64, "File", &[SAVE, FLOAT][..]),
            (2, "Edit", &[UNDO, REDO][..]),
            (3, "View", &[CONSOLE, RESET_CAMERA, SNAP, INSPECT][..]),
            (4, "Help", &[HELP][..]),
        ]
        .map(|(id, label, commands)| {
            record([
                ("id", id.into()),
                ("label", label.into()),
                ("icon", UiValue::Null),
                ("shortcut", UiValue::Null),
                ("disabled", false.into()),
                ("close_on_select", UiValue::Null),
                (
                    "items",
                    list(commands.iter().filter_map(|&command| {
                        let available = availability(command);
                        (available != CommandAvailability::Hidden).then(|| {
                            menu_entry(
                                command.fields(
                                    store
                                        .action_interner()
                                        .lookup(command.name)
                                        .expect("registered command"),
                                    available != CommandAvailability::Enabled,
                                    (command.name == SNAP.name).then_some(snap),
                                    primary,
                                    icons,
                                ),
                                false,
                            )
                        })
                    })),
                ),
            ])
        }),
    )
}

fn toolbar_rows(
    store: &DataStore,
    icons: &CommandIcons,
    platform: ShortcutPlatform,
    mut disabled: impl FnMut(Command) -> bool,
) -> UiValue {
    let primary = primary_shortcut_label(platform);
    list(TOOLBAR_COMMANDS.map(|(command, _)| {
        let id = store
            .action_interner()
            .lookup(command.name)
            .expect("registered command");
        record(command.fields(id, disabled(command), None, primary, icons))
    }))
}

fn menu_entry(fields: [(&str, UiValue); 6], separator: bool) -> UiValue {
    record(fields.into_iter().chain([
        ("separator", separator.into()),
        ("destructive", false.into()),
        ("kind", 0_u64.into()),
        ("group", "".into()),
        ("default_checked", false.into()),
        ("close_on_select", UiValue::Null),
        ("items", list([])),
    ]))
}

fn context_point(point: [f32; 2]) -> UiValue {
    list(point.map(|coordinate| UiValue::F64(f64::from(coordinate))))
}

const ASSET_FOLDERS: [&str; 6] = ["all", "Mesh", "Texture", "Material", "Layout", "Shader"];

fn set_asset_folder(store: &mut DataStore, name: &str) {
    let mut path = vec![record([("id", 0_u64.into()), ("label", "Project".into())])];
    if let Some(index) = ASSET_FOLDERS
        .iter()
        .position(|folder| *folder == name)
        .filter(|index| *index != 0)
    {
        path.push(record([
            ("id", (index as u64).into()),
            ("label", name.into()),
        ]));
    }
    set_value(store, "editor.asset_path", list(path));
    set_value(
        store,
        "editor.asset_inventory",
        list(
            project_assets()
                .filter(|asset| name == "all" || name == asset.asset_type)
                .map(|asset| {
                    record([
                        ("id", asset.id.0.into()),
                        ("label", asset.name.as_str().into()),
                        ("kind", asset.asset_type.as_str().into()),
                    ])
                }),
        ),
    );
}

fn project_assets() -> impl Iterator<Item = AssetInfo> {
    [
        (STAGE, "stage", "Stage", "Mesh"),
        (OPTICS, "optics", "Optics", "Material"),
        (AssetId(803), "sky", "Studio Sky", "Texture"),
        (PROXY_MESH, "proxy", "Proxy", "Mesh"),
        (
            AssetId(1_001),
            "examples/hud_assets/hud_atlas.png",
            "HUD Atlas",
            "Texture",
        ),
        (
            AssetId(1_002),
            "examples/hud_glow.wgsl",
            "HUD Glow",
            "Shader",
        ),
        (
            AssetId(1_003),
            "examples/hud_particles.wgsl",
            "HUD Particles",
            "Shader",
        ),
        (AssetId(1_004), "examples/hud.fret", "Flight HUD", "Layout"),
        (
            AssetId(1_005),
            "examples/phantom_hud.fret",
            "Phantom HUD",
            "Layout",
        ),
        (
            AssetId(1_006),
            "examples/editor.fret",
            "Editor Workbench",
            "Layout",
        ),
        (
            AssetId(1_007),
            "registries/fret-ui-studio/themes/dark.fret",
            "Studio Dark",
            "Theme",
        ),
        (
            AssetId(1_008),
            "registries/fret-ui-studio/themes/light.fret",
            "Studio Light",
            "Theme",
        ),
        (
            AssetId(1_009),
            "registries/fret-ui-studio/themes/high_contrast.fret",
            "Studio High Contrast",
            "Theme",
        ),
        (
            AssetId(1_010),
            "registries/fret-ui-icons/index.fret",
            "Fret Icons",
            "Icon Set",
        ),
        (
            AssetId(1_011),
            "crates/fret-host/examples/editor/color_picker.wgsl",
            "Color Plane",
            "Shader",
        ),
        (
            AssetId(1_012),
            "kits/fret-test/tests/fixtures/curve_editor.wgsl",
            "Curve Editor",
            "Shader",
        ),
    ]
    .into_iter()
    .map(|(id, reference, name, kind)| AssetInfo {
        id,
        reference: reference.into(),
        name: name.into(),
        asset_type: kind.into(),
    })
}

fn record<'a>(fields: impl IntoIterator<Item = (&'a str, UiValue)>) -> UiValue {
    UiValue::Object(Arc::new(
        fields
            .into_iter()
            .map(|(name, value)| (name.into(), value))
            .collect(),
    ))
}

fn list(items: impl IntoIterator<Item = UiValue>) -> UiValue {
    UiValue::List(items.into_iter().collect())
}

pub(super) struct Preview {
    pub mount: MountedBlueprint,
    skin: MountedBlueprint,
    inspector: InspectorController,
    picker: AssetPicker,
    field: FieldKind,
    pub(super) trigger: NodeId,
    panel: NodeId,
    suggestions: NodeId,
    search: ControlId,
    open: PathId,
    reference: SmolStr,
    query: SmolStr,
    revision: u64,
}

impl Preview {
    pub fn new(
        blueprint: UiBlueprint,
        skin: UiBlueprint,
        catalog: &AssetCatalog,
        document: &Document,
        text: &mut TextLayoutCache,
    ) -> Result<(Self, Box<HostedSurface>)> {
        let mut store = DataStore::new();
        super::docking::DockChrome::seed(&mut store, super::PREVIEW);
        let (mut ui, mount) = mount_surface(blueprint, "EditorPreview", store, text)?;
        for command in [UNDO, REDO] {
            let action = ui.store.action_interner_mut().intern(command.name);
            ui.tree
                .commands_mut()
                .register(CommandDescriptor::new(action, command.label));
        }
        let fields = find(&ui, "preview_fields")?;
        let module = compile_skin(skin)?;
        let skin = module.mount(
            &mut ui.tree,
            &mut ui.store,
            "PreviewInspector",
            MountOptions {
                track_changes: true,
                environment: EnvironmentScope::Shared(ui.root),
                ..Default::default()
            },
        )?;
        ui.tree.append_child(fields, skin.root())?;
        let panel = find(&ui, "asset-picker-panel")?;
        let trigger = find(&ui, "preview-mesh")?;
        ui.tree.set_drop_target(
            trigger,
            Some(DropTarget {
                accepts: [ASSET_DRAG].into_iter().collect(),
                ..Default::default()
            }),
        );
        ui.controls.attach(&mut ui.tree, &mut ui.store, &skin)?;
        let picker = AssetPicker::attach(
            &mut ui.tree,
            &mut ui.store,
            &mut ui.controls,
            &skin,
            panel,
            AssetPickerConfig::default(),
        )?;
        let search = ui
            .controls
            .control(picker.parts().search)
            .ok_or("Missing asset search control")?;
        let suggestions = ui
            .controls
            .state(search)
            .and_then(|state| state.part(PartId("content")))
            .ok_or("Missing asset suggestions")?;
        let open = skin
            .local_path(skin.root_instance(), "open")
            .ok_or("Missing asset picker open state")?;
        let field = document
            .targets
            .preview
            .schema()
            .field_kind(MESH)
            .cloned()
            .ok_or("Missing Preview Mesh schema")?;
        let mut inspector = InspectorController::default();
        inspector.set_selection(DOCUMENT, [PREVIEW_OBJECT]);
        let mut preview = Self {
            mount,
            skin,
            inspector,
            picker,
            field,
            trigger,
            panel,
            suggestions,
            search,
            open,
            reference: SmolStr::default(),
            query: SmolStr::default(),
            revision: 0,
        };
        preview.refresh_reference(&mut ui, catalog, document)?;
        ui.layout(super::screen([432, 400]), text);
        Ok((preview, ui))
    }

    pub fn mounts(&mut self) -> [&mut MountedBlueprint; 2] {
        [&mut self.mount, &mut self.skin]
    }

    pub fn route_input(
        &mut self,
        ui: &mut HostedSurface,
        catalog: &AssetCatalog,
        response: &mut InputResponse,
    ) -> Result<()> {
        for attempt in ui
            .tree
            .take_matching_dismiss_attempts(|attempt| attempt.root == self.suggestions)
        {
            response.consumed |=
                ui.controls
                    .resolve_collection_dismissal(&mut ui.tree, &ui.store, attempt, true);
        }
        if ui
            .controls
            .collection(self.search)
            .is_some_and(|state| state.filter_query() != self.query)
        {
            self.refresh_assets(ui, catalog)?;
        }
        if ui.tree.layers().contains(self.panel) {
            self.picker.refresh_layout(
                &mut ui.tree,
                &mut ui.store,
                &mut ui.controls,
                &mut self.skin,
            )?;
        }
        Ok(())
    }

    pub fn semantic(
        &mut self,
        ui: &mut HostedSurface,
        catalog: &AssetCatalog,
        request: SemanticActionRequest,
    ) -> bool {
        ui.tree.layers().contains(self.panel)
            && self.picker.dispatch_semantic(
                &mut ui.tree,
                &mut ui.store,
                &mut ui.controls,
                catalog,
                SeatId::PRIMARY,
                request,
            )
    }

    pub fn prepare(
        &mut self,
        ui: &mut HostedSurface,
        catalog: &AssetCatalog,
        document: &Document,
    ) -> Result<()> {
        if self.revision != document.targets.preview.mesh_revision {
            self.refresh_reference(ui, catalog, document)?;
        }
        if ui.tree.layers().contains(self.panel) {
            self.picker.refresh_layout(
                &mut ui.tree,
                &mut ui.store,
                &mut ui.controls,
                &mut self.skin,
            )?;
        }
        Ok(())
    }

    pub fn actions(
        &mut self,
        ui: &mut HostedSurface,
        catalog: &AssetCatalog,
        document: &mut Document,
        actions: Vec<PublishedAction>,
    ) -> Result<(bool, Vec<HistoryDirection>)> {
        let mut changed = false;
        let mut replays = Vec::new();
        for published in actions {
            if !published.is_deliverable_in(&ui.tree) {
                continue;
            }
            let action = published.action;
            if let UiAction::Trigger {
                source, action: id, ..
            } = &action
            {
                match ui.store.action_interner().resolve(*id) {
                    Some("editor.preview_asset_open") if *source == self.trigger => {
                        let open = !ui.tree.layers().contains(self.panel);
                        if open {
                            self.feedback(ui, "");
                            self.refresh_assets(ui, catalog)?;
                            let _ = ui.store.set(self.open, true.into());
                        } else {
                            self.close_picker(ui);
                        }
                        continue;
                    }
                    Some("editor.preview_asset_dismissed") if *source == self.panel => {
                        self.close_picker(ui);
                        continue;
                    }
                    _ => {}
                }
            }
            let request = self.picker.request(&ui.tree, &ui.controls, &action);
            let assignment = match &action {
                UiAction::DragDrop {
                    target,
                    payload,
                    zone: DropZone::Inside,
                    ..
                } if *target == self.trigger && payload.kind == ASSET_DRAG => {
                    let [handle] = payload.handles.as_slice() else {
                        self.feedback(ui, "Drop one available Mesh asset");
                        continue;
                    };
                    Some(AssetAssignment::Set(AssetId(*handle)))
                }
                UiAction::Trigger {
                    source,
                    action,
                    seat,
                    ..
                } if ui.store.action_interner().resolve(*action)
                    == Some("editor.preview_result") =>
                {
                    let semantics_id = ui.tree.semantics_id(*source);
                    self.picker.dispatch_semantic(
                        &mut ui.tree,
                        &mut ui.store,
                        &mut ui.controls,
                        catalog,
                        *seat,
                        SemanticActionRequest {
                            target: *source,
                            semantics_id,
                            action: SemanticsActions::ACTIVATE,
                            numeric: None,
                        },
                    );
                    continue;
                }
                _ => request.map(|request| request.assignment),
            };
            let Some(assignment) = assignment else {
                replays.extend(HistoryDirection::from_action(&ui.store, &action));
                continue;
            };
            self.inspector.refresh(&document.targets);
            match document.edit(|sink| self.inspector.assign_asset(MESH, catalog, assignment, sink))
            {
                Ok(receipt) => {
                    changed |= !receipt.applied.changes.is_empty();
                    if let Some(request) = request {
                        request.acknowledge(
                            &mut ui.tree,
                            &mut ui.store,
                            &mut ui.controls,
                            Ok(document.targets.preview.mesh_revision),
                        );
                    }
                    self.close_picker(ui);
                    self.feedback(ui, "");
                    self.refresh_reference(ui, catalog, document)?;
                }
                Err(issue) => {
                    self.feedback(ui, issue.message.as_str());
                    if let Some(request) = request {
                        request.acknowledge(
                            &mut ui.tree,
                            &mut ui.store,
                            &mut ui.controls,
                            Err(issue),
                        );
                    }
                }
            }
        }
        Ok((changed, replays))
    }

    fn close_picker(&mut self, ui: &mut HostedSurface) {
        let _ = ui.tree.close_layer(self.suggestions);
        let _ = ui.store.set(self.open, false.into());
    }

    fn feedback(&self, ui: &mut HostedSurface, message: &str) {
        let _ = self.skin.set_local(
            &mut ui.store,
            self.skin.root_instance(),
            "feedback",
            message.into(),
        );
    }

    fn refresh_reference(
        &mut self,
        ui: &mut HostedSurface,
        catalog: &AssetCatalog,
        document: &Document,
    ) -> Result<()> {
        let preview = &document.targets.preview;
        self.reference = preview.mesh.as_str().into();
        self.revision = preview.mesh_revision;
        let name = catalog
            .by_reference(&preview.mesh)
            .map_or("Drop a Mesh from the Asset Browser", |asset| {
                asset.name.as_str()
            });
        set_label(&mut ui.store, "editor.preview_status", name);
        self.refresh_assets(ui, catalog)
    }

    fn refresh_assets(&mut self, ui: &mut HostedSurface, catalog: &AssetCatalog) -> Result<()> {
        self.picker.refresh(
            &mut ui.tree,
            &mut ui.store,
            &mut ui.controls,
            &mut self.skin,
            catalog,
            &self.field,
            &self.reference,
        )?;
        self.query = ui
            .controls
            .collection(self.search)
            .ok_or("Missing asset search state")?
            .filter_query()
            .into();
        Ok(())
    }
}
