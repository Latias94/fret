use std::{
    iter::successors,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
};

use fret_core::input::ShortcutPlatform;
use fret_core::semantics::SemanticsRole;
use fret_core::{
    CommandAvailability, CommandContext, CommandDescriptor, InputEvent, InputResponse, NodeId,
    SeatId, UiAction, UiTree, UiValue,
};
use fret_data::{
    DataStore, UiBlueprint,
    patch::{EnvironmentScope, MountedBlueprint},
};
use fret_host::session::{ClipboardService, HostedSurface};
use fret_widgets::BuiltInspector;
use fret_widgets::asset::{ASSET_DRAG, AssetCatalog, AssetId, AssetInfo};
use fret_widgets::color::ColorPickerController;
use fret_widgets::property_inspector::InspectorAction;

use super::model::{Document, PREVIEW_OBJECT, TINT};
use super::{HistoryDirection, Result, find, mount_surface, set_label, set_value};

pub(super) const STAGE: AssetId = AssetId(701);
pub(super) const OPTICS: AssetId = AssetId(502);
pub(super) const PROXY_MESH: AssetId = AssetId(903);

pub(super) struct Studio {
    pub catalog: AssetCatalog,
    pub color: ColorPickerController,
    context_panel: NodeId,
    menu_scope: NodeId,
    can_undo: Arc<AtomicBool>,
}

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
    "M4 4h16v16H4z M12 4v16",
);
const UNDO: Command = Command::new(
    "editor.undo",
    "Undo",
    "Primary+Z",
    "M9 4 4 9l5 5 M4 9h11a5 5 0 0 1 0 10h-3",
);
const REDO: Command = Command::new(
    "editor.redo",
    "Redo",
    "Primary+Shift+Z",
    "m15 4 5 5-5 5 M20 9H9a5 5 0 0 0 0 10h3",
);
const CONSOLE: Command = Command::new(
    "editor.show_console",
    "Log Console",
    "",
    "M5 5h14v14H5z M7 9l3 3-3 3m5 0h4",
);
const RESET_CAMERA: Command = Command::new(
    "editor.reset_camera",
    "Reset camera",
    "",
    "M4 5v5h5 M4 10a8 8 0 1 1 1.4 7.5",
);
const INSPECT: Command = Command::new("editor.visual_inspector", "Inspect UI", "", "M4 5h16v14H4z");
const HELP: Command = Command::new("editor.help", "Editor controls", "", "");
const RENAME: Command = Command::new("editor.rename", "Rename", "F2", "m4 16-1 5 5-1L20 8l-4-4Z");
const DELETE: Command = Command::new(
    "editor.delete",
    "Delete",
    "Delete",
    "M4 7h16M9 7V4h6v3M6 7l1 13h10l1-13",
);
const COPY_ASSET: Command = Command::new(
    "editor.copy_asset",
    "Copy asset name",
    "",
    "M8 8h12v12H8z M4 16V4h12",
);
const COPY_FIELD: Command = Command::new(
    "editor.copy_field",
    "Copy property name",
    "",
    "M8 8h12v12H8z M4 16V4h12",
);
const SNAP: Command = Command::new("editor.toggle_snap", "Snap orbit to 15°", "", "");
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

    fn row(self, disabled: bool, checked: Option<bool>, primary: &str) -> UiValue {
        record([
            ("id", self.name.into()),
            ("label", self.label.into()),
            (
                "shortcut",
                self.shortcut.replace("Primary", primary).as_str().into(),
            ),
            ("disabled", UiValue::Bool(disabled)),
            ("checked", checked.map_or(UiValue::Null, UiValue::Bool)),
            (
                "icon",
                if self.icon.is_empty() {
                    UiValue::Null
                } else {
                    self.icon.into()
                },
            ),
        ])
    }
}

impl Studio {
    pub fn seed(store: &mut DataStore) {
        for (path, value) in [
            ("editor.context_open", UiValue::Bool(false)),
            ("editor.rename_open", UiValue::Bool(false)),
            ("editor.color_open", UiValue::Bool(false)),
            ("editor.sv_material", UiValue::I64(0)),
            ("editor.context_point", UiValue::Vec2([0.0; 2])),
            ("editor.context_items", list([])),
            ("editor.active_asset", "".into()),
            ("editor.status", "Scene ready".into()),
            ("editor.asset_kind", UiValue::I64(i64::from(ASSET_DRAG.0))),
        ] {
            set_value(store, path, value);
        }
        set_asset_folder(store, "all");
        set_value(
            store,
            "editor.menus",
            menu_bar(false, ShortcutPlatform::default(), |_| {
                CommandAvailability::Enabled
            }),
        );
    }

    pub fn new(
        ui: &mut HostedSurface,
        mount: &MountedBlueprint,
        inspector: &BuiltInspector,
        document: &Document,
    ) -> Result<Self> {
        let can_undo = Arc::new(AtomicBool::new(document.history.undo_len() != 0));
        for command in [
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
        ] {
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
                        let key = tree.key(row)?;
                        Some(if command.name == DELETE.name {
                            list([key.into()])
                        } else {
                            key.into()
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
        let sv = find(ui, "color-picker-sv")?;
        let color =
            ColorPickerController::attach(&ui.tree, mount, sv).ok_or("ColorPickerPopover parts")?;
        let menu_scope = find(ui, "menu-bar").or_else(|_| find(ui, "editor-menu"))?;
        ui.widgets.defer_menu_selection_in(Some(menu_scope));
        let mut studio = Self {
            catalog: AssetCatalog::new(project_assets())?,
            color,
            context_panel: find(ui, "context-panel")?,
            menu_scope,
            can_undo,
        };
        studio.refresh_color(ui, inspector, document);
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
        for (command, path) in TOOLBAR_COMMANDS {
            let disabled = action_id(ui, command.name).is_none_or(|action| {
                ui.tree.evaluate_command(action, &context, None) != CommandAvailability::Enabled
            });
            set_value(&mut ui.store, path, disabled.into());
        }
    }

    pub fn refresh_menu_bar(&self, ui: &mut HostedSurface, snap: bool) {
        let panel = ui
            .tree
            .surface_layers(ui.root)
            .rfind(|layer| {
                successors(Some(layer.root), |&node| ui.tree.parent(node))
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
        let menus = menu_bar(snap, ui.tree.shortcut_platform(), |command| {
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
        });
        set_value(&mut ui.store, "editor.menus", menus);
    }

    pub fn color_input(
        &mut self,
        ui: &mut HostedSurface,
        event: Option<&InputEvent>,
        response: &mut InputResponse,
        inspector: &mut BuiltInspector,
        document: &mut Document,
    ) -> Result<bool> {
        let Document { targets, history } = document;
        let pointer = if let Some(event) = event {
            self.color.input(
                &mut ui.tree,
                &mut ui.store,
                &mut ui.widgets,
                inspector,
                targets,
                history,
                TINT,
                event,
                response,
            )?
        } else {
            false
        };
        let changes = self.color.drain_actions(
            &mut ui.tree,
            &mut ui.store,
            &mut ui.widgets,
            inspector,
            targets,
            history,
            TINT,
        )?;
        Ok(pointer || changes != 0)
    }

    pub fn cancel_color(
        &mut self,
        ui: &mut HostedSurface,
        inspector: &mut BuiltInspector,
        document: &mut Document,
    ) -> Result<()> {
        self.color.cancel(
            &mut ui.tree,
            &mut ui.store,
            &mut ui.widgets,
            inspector,
            &mut document.targets,
            TINT,
        )?;
        set_value(&mut ui.store, "editor.color_open", UiValue::Bool(false));
        Ok(())
    }

    pub fn refresh_color(
        &mut self,
        ui: &mut HostedSurface,
        inspector: &BuiltInspector,
        document: &Document,
    ) {
        let _ = self
            .color
            .refresh(&mut ui.store, inspector, &document.targets, TINT);
    }

    pub fn handle_action(
        &mut self,
        ui: &mut HostedSurface,
        action: &UiAction,
        clipboard: &mut ClipboardService,
        inspector: &BuiltInspector,
        document: &Document,
    ) -> Result<bool> {
        let UiAction::Trigger {
            source,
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
        match ui.store.action_interner().resolve(*action) {
            Some("editor.color_show") => {
                let open = !ui.tree.layers().contains(self.color.panel())
                    && self
                        .color
                        .refresh(&mut ui.store, inspector, &document.targets, TINT);
                set_value(&mut ui.store, "editor.color_open", UiValue::Bool(open));
            }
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
                        items.push(record([
                            ("id", "separator".into()),
                            ("separator", UiValue::Bool(true)),
                        ]));
                    }
                    let enabled = availability == CommandAvailability::Enabled;
                    items.push(command.row(!enabled, None, primary));
                }
                if !ui
                    .tree
                    .set_next_layer_command_context(self.context_panel, Arc::clone(context))
                {
                    return Ok(true);
                }
                set_value(&mut ui.store, "editor.context_items", list(items));
                set_value(&mut ui.store, "editor.context_point", UiValue::Vec2(point));
                set_value(&mut ui.store, "editor.context_open", UiValue::Bool(true));
            }
            Some("editor.context_close") => {
                set_value(&mut ui.store, "editor.context_open", UiValue::Bool(false));
            }
            Some("editor.context_command") => {
                if let Some((id, context)) = arg
                    .and_then(|name| action_id(ui, name))
                    .zip(command_context.as_deref())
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
                let panel = successors(Some(*source), |&node| ui.tree.parent(node))
                    .find(|&node| ui.tree.layer_surface(node) == Some(ui.root));
                if let Some(id) = arg.and_then(|name| action_id(ui, name))
                    && let Some(panel) = panel
                    && let Some(context) = command_context.as_deref()
                {
                    let _ = ui
                        .tree
                        .execute_overlay_command(panel, id, context, None, *source_kind);
                }
            }
            Some("editor.toolbar_command") => {
                self.update_history_availability(document.history.undo_len());
                if let Some(id) = arg.and_then(|name| action_id(ui, name))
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
            Some("editor.select_asset") => {
                let id = arg.unwrap_or_default();
                set_label(&mut ui.store, "editor.active_asset", id);
                if let Some(asset) = id.parse().ok().and_then(|id| self.catalog.get(AssetId(id))) {
                    set_asset_folder(&mut ui.store, asset.asset_type.as_str());
                }
            }
            Some("editor.asset_folder") => set_asset_folder(&mut ui.store, arg.unwrap_or("all")),
            _ => return Ok(false),
        }
        Ok(true)
    }
}

fn toolbar_context(ui: &HostedSurface, seat: SeatId) -> Option<CommandContext> {
    ui.tree
        .capture_command_context(ui.root, seat, Some(ui.root))
}

fn action_id(ui: &mut HostedSurface, name: &str) -> Option<fret_core::ActionId> {
    let action = ui.store.action_interner_mut().intern(name);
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
    snap: bool,
    platform: ShortcutPlatform,
    mut availability: impl FnMut(Command) -> CommandAvailability,
) -> UiValue {
    let primary = primary_shortcut_label(platform);
    list(
        [
            ("file", "File", &[SAVE, FLOAT][..]),
            ("edit", "Edit", &[UNDO, REDO][..]),
            ("view", "View", &[CONSOLE, RESET_CAMERA, SNAP, INSPECT][..]),
            ("help", "Help", &[HELP][..]),
        ]
        .map(|(id, label, commands)| {
            record([
                ("id", id.into()),
                ("label", label.into()),
                (
                    "items",
                    list(commands.iter().filter_map(|&command| {
                        let available = availability(command);
                        (available != CommandAvailability::Hidden).then(|| {
                            command.row(
                                available != CommandAvailability::Enabled,
                                (command.name == SNAP.name).then_some(snap),
                                primary,
                            )
                        })
                    })),
                ),
            ])
        }),
    )
}

fn set_asset_folder(store: &mut DataStore, name: &str) {
    let mut path = vec![record([("id", "all".into()), ("label", "Project".into())])];
    if name != "all" {
        path.push(record([("id", name.into()), ("label", name.into())]));
    }
    set_value(store, "editor.asset_path", list(path));
    set_value(
        store,
        "editor.asset_tiles",
        list(
            project_assets()
                .into_iter()
                .filter(|asset| name == "all" || name == asset.asset_type)
                .map(|asset| {
                    record([
                        ("id", asset.id.0.to_string().as_str().into()),
                        ("label", asset.name.as_str().into()),
                        ("kind", asset.asset_type.as_str().into()),
                    ])
                }),
        ),
    );
}

fn project_assets() -> [AssetInfo; 4] {
    [
        (STAGE, "stage", "Stage", "Mesh"),
        (OPTICS, "optics", "Optics", "Material"),
        (AssetId(803), "sky", "Studio Sky", "Texture"),
        (PROXY_MESH, "proxy", "Proxy", "Mesh"),
    ]
    .map(|(id, reference, name, kind)| AssetInfo {
        id,
        reference: reference.into(),
        name: name.into(),
        asset_type: kind.into(),
    })
}

fn record<const N: usize>(fields: [(&str, UiValue); N]) -> UiValue {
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
    pub inspector: BuiltInspector,
    revision: u64,
}

impl Preview {
    pub fn new(
        blueprint: UiBlueprint,
        skin: UiBlueprint,
        font: fret_core::text::Blob<u8>,
        document: &Document,
        interactive: bool,
    ) -> Result<(Self, HostedSurface)> {
        let mut store = DataStore::new();
        set_label(
            &mut store,
            "editor.preview_status",
            "Drop a Mesh from the Asset Browser",
        );
        let (mut ui, mount) = mount_surface(blueprint, "EditorPreview", store, font, interactive)?;
        for command in [UNDO, REDO] {
            let action = ui.store.action_interner_mut().intern(command.name);
            ui.tree
                .commands_mut()
                .register(CommandDescriptor::new(action, command.label));
        }
        let inspector = BuiltInspector::from_targets_with_environment(
            &mut ui.tree,
            &mut ui.store,
            &mut ui.widgets,
            &document.targets,
            &[PREVIEW_OBJECT],
            skin,
            EnvironmentScope::Shared(ui.root),
        )?;
        let fields = find(&ui, "preview_fields")?;
        ui.tree.append_child(fields, inspector.root)?;
        ui.layout(super::screen([432, 400]));
        Ok((
            Self {
                mount,
                inspector,
                revision: document.targets.preview.mesh_revision,
            },
            ui,
        ))
    }

    pub fn prepare(
        &mut self,
        ui: &mut HostedSurface,
        catalog: &AssetCatalog,
        document: &Document,
    ) -> Result<()> {
        let preview = &document.targets.preview;
        if self.revision != preview.mesh_revision {
            self.inspector.refresh_targets_with_assets(
                &mut ui.tree,
                &mut ui.store,
                &mut ui.widgets,
                &document.targets,
                catalog,
            )?;
            let name = catalog
                .by_reference(&preview.mesh)
                .map_or("Drop a Mesh from the Asset Browser", |asset| {
                    asset.name.as_str()
                });
            set_label(&mut ui.store, "editor.preview_status", name);
            self.revision = preview.mesh_revision;
        }
        Ok(())
    }

    pub fn actions(
        &mut self,
        ui: &mut HostedSurface,
        catalog: &AssetCatalog,
        document: &mut Document,
        response: &mut InputResponse,
    ) -> Result<(bool, Vec<HistoryDirection>)> {
        let Document { targets, history } = document;
        let actions = self.inspector.drain_target_actions_with_assets(
            &mut ui.tree,
            &mut ui.store,
            &mut ui.widgets,
            targets,
            history,
            catalog,
            response,
        )?;
        let mut changed = false;
        let mut replays = Vec::new();
        for action in actions {
            match action {
                InspectorAction::BatchApplied(_) => changed = true,
                InspectorAction::Forward(action) => {
                    replays.extend(HistoryDirection::from_action(&ui.store, &action));
                }
                _ => {}
            }
        }
        Ok((changed, replays))
    }
}
