use std::sync::Arc;

use fret_base::fuzzy_match;
use fret_core::{
    CommandAvailability, CommandDescriptor, NodeId, PseudoState, SeatId, UiAction, UiValue,
};
use fret_host::session::HostedSurface;

use super::{find, get_str, set_label, set_value};

const OPEN: &str = "editor.palette_open";

fn is_open(ui: &HostedSurface, panel: NodeId) -> bool {
    ui.tree.layers().contains(panel) && !ui.tree.pseudo_state(panel).contains(PseudoState::EXITING)
}

pub(super) fn register(ui: &mut HostedSurface) {
    let action = ui.store.action_interner_mut().intern(OPEN);
    ui.tree
        .commands_mut()
        .register(CommandDescriptor::new(action, "Open command palette"));
}

pub(super) fn seed(store: &mut fret_data::DataStore) {
    set_value(store, "editor.palette_open", false.into());
    set_value(
        store,
        "editor.palette_rows",
        UiValue::List(Default::default()),
    );
    set_label(store, "editor.palette_query", "");
}

pub(super) fn refresh(ui: &mut HostedSurface) {
    let Ok(panel) = find(ui, "palette-panel") else {
        return;
    };
    let open = is_open(ui, panel);
    let Some(context) = open
        .then(|| {
            ui.tree
                .layer_command_context(panel, SeatId::PRIMARY)
                .cloned()
        })
        .flatten()
        .or_else(|| {
            ui.tree
                .capture_command_context(ui.root, SeatId::PRIMARY, ui.tree.focused())
                .map(Arc::new)
        })
    else {
        return;
    };
    let query = get_str(&ui.store, "editor.palette_query").unwrap_or_default();
    let mut matches: Vec<_> = ui
        .tree
        .commands()
        .iter()
        .filter_map(|command| {
            let id = ui.store.action_interner().resolve(command.action)?;
            if id == OPEN {
                return None;
            }
            let matched = fuzzy_match(command.label.as_str(), query.trim())?;
            let available = if open {
                ui.tree
                    .evaluate_overlay_command(panel, command.action, &context, None)
            } else {
                ui.tree.evaluate_command(command.action, &context, None)
            };
            if available == CommandAvailability::Hidden {
                return None;
            }
            Some((
                matched.score,
                id,
                command.label.as_str(),
                available == CommandAvailability::Enabled,
            ))
        })
        .collect();
    matches.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.2.cmp(b.2)));
    let rows = matches
        .into_iter()
        .map(|(_, id, label, enabled)| {
            UiValue::Object(Arc::new(
                [
                    ("id".into(), id.into()),
                    ("label".into(), label.into()),
                    ("disabled".into(), (!enabled).into()),
                ]
                .into_iter()
                .collect(),
            ))
        })
        .collect();
    set_value(&mut ui.store, "editor.palette_rows", UiValue::List(rows));
}

pub(super) fn handle(ui: &mut HostedSurface, action: &UiAction) -> bool {
    let UiAction::Trigger {
        action,
        payload,
        source_kind,
        seat,
        command_context,
        ..
    } = action
    else {
        return false;
    };
    let Some(name) = ui.store.action_interner().resolve(*action) else {
        return false;
    };
    let Ok(panel) = find(ui, "palette-panel") else {
        return false;
    };
    match name {
        OPEN => {
            if !is_open(ui, panel) {
                if let Some(context) = command_context.clone().or_else(|| {
                    ui.tree
                        .capture_command_context(ui.root, *seat, ui.tree.focused())
                        .map(Arc::new)
                }) {
                    let _ = ui.tree.set_next_layer_command_context(panel, context);
                }
                set_label(&mut ui.store, "editor.palette_query", "");
                refresh(ui);
                set_value(&mut ui.store, "editor.palette_open", true.into());
            }
        }
        "editor.palette_close" => set_value(&mut ui.store, "editor.palette_open", false.into()),
        "editor.palette_select" | "editor.palette_submit" => {
            let first_enabled = || {
                let rows = ui
                    .store
                    .get(ui.store.find_path("editor.palette_rows")?)?
                    .as_list()?;
                rows.iter().filter_map(UiValue::as_object).find_map(|row| {
                    (row.get("disabled")?.as_bool() == Some(false))
                        .then(|| row.get("id")?.as_str())
                        .flatten()
                })
            };
            let id = payload
                .as_ref()
                .and_then(UiValue::as_str)
                .or_else(first_enabled)
                .and_then(|name| {
                    ui.tree
                        .commands()
                        .iter()
                        .find(|command| {
                            ui.store.action_interner().resolve(command.action) == Some(name)
                        })
                        .map(|command| command.action)
                });
            let context = ui.tree.layer_command_context(panel, *seat).cloned();
            if let Some((id, context)) = id.zip(context)
                && ui
                    .tree
                    .execute_overlay_command(panel, id, &context, None, *source_kind)
            {
                set_value(&mut ui.store, "editor.palette_open", false.into());
            }
        }
        _ => return false,
    }
    true
}
