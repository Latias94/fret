use std::{iter::successors, sync::Arc};

use fret_base::{ControlKind, ControlState, PartId, fuzzy_match};
use fret_core::{
    ActionId, CommandAvailability, CommandDescriptor, NodeId, PseudoState, SeatId, UiAction,
    UiValue,
    behaviors::{Animation, AnimationFill, KeyframeTrack, MotionProperty},
};
use fret_host::session::HostedSurface;

use super::{find, get_str, set_label, set_value};

const OPEN: &str = "editor.palette_open";

pub(super) fn control(ui: &HostedSurface) -> Option<&ControlState> {
    let label = find(ui, "palette-open").ok()?;
    successors(ui.tree.parent(label), |&node| ui.tree.parent(node))
        .filter_map(|node| {
            ui.controls
                .control(node)
                .and_then(|id| ui.controls.state(id))
        })
        .find(|state| state.spec().kind == ControlKind::CommandPalette)
}

pub(super) fn panel(ui: &HostedSurface) -> Option<NodeId> {
    control(ui)?.part(PartId("content"))
}

fn is_open(ui: &HostedSurface, panel: NodeId) -> bool {
    ui.tree.layers().contains(panel) && !ui.tree.pseudo_state(panel).contains(PseudoState::EXITING)
}

pub(super) fn register(ui: &mut HostedSurface) {
    let action = ui.store.action_interner_mut().intern(OPEN);
    ui.tree
        .commands_mut()
        .register(CommandDescriptor::new(action, "Open command palette"));
    if let Some(trigger) = control(ui).and_then(|state| state.part(PartId("trigger"))) {
        ui.tree.set_click_action(trigger, Some(action));
    }
    if let Some(panel) = panel(ui)
        && let Ok(fade) = KeyframeTrack::new(
            MotionProperty::Opacity,
            vec![(0.0, 1.0.into()), (1.0, 0.0.into())],
        )
    {
        ui.tree.set_exit_animation(
            panel,
            Some(Arc::new(Animation {
                duration: 0.12,
                fill: AnimationFill::Forwards,
                tracks: vec![fade],
                ..Animation::default()
            })),
        );
    }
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
    let Some(panel) = panel(ui) else {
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
                command.action,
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
                    ("id".into(), u64::from(id.0).into()),
                    ("label".into(), label.into()),
                    ("disabled".into(), (!enabled).into()),
                    ("shortcut".into(), UiValue::Null),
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
    if !matches!(
        name,
        OPEN | "editor.palette_close" | "editor.palette_select" | "editor.palette_submit"
    ) {
        return false;
    }
    let Some(panel) = panel(ui) else {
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
                        .then(|| row.get("id")?.as_u64())
                        .flatten()
                })
            };
            let id = payload
                .as_ref()
                .and_then(UiValue::as_u64)
                .or_else(first_enabled)
                .and_then(|key| u32::try_from(key).ok())
                .map(ActionId);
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
