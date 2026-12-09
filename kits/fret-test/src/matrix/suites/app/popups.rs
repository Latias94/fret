use fret_a11y::accesskit::{Action, Live, Orientation, Role};
use fret_base::Toast;
use fret_core::{InputEvent, KeyCode, NodeId, PointerButton, PointerId, input::PointerPhase};

use crate::matrix::{
    MatrixSession, Modality, Perturbation, StepError,
    drivers::{
        MenuDriver, OverlayDriver, activate, choose_item, focus, form::enter_text, key, press,
        release,
    },
    harness::{focused, require},
    suites::trigger_count,
};

/// Filters a Combobox and commits the remaining option, then verifies it on reopening.
/// Maps `filter.trigger`, `filter.editor`, `filter.panel`, `filter.hidden`, and `filter.match`.
pub fn run_combobox_contract(session: &mut MatrixSession<'_>) -> Result<(), StepError> {
    filter_to_pear(session)?;
    choose_item(session, "filter.match")?;
    require(presented(session, "filter.panel")?.is_none(), || {
        "combobox stayed open after selection".into()
    })?;
    require(
        focused(session, session.modality().seat()) == Some(session.node("filter.trigger")?),
        || "combobox did not restore focus to its trigger".into(),
    )?;
    activate(session, "filter.trigger")?;
    if session.accesskit().is_some() {
        let item = session.node("filter.match")?;
        require(
            session.accesskit_node(item).is_some_and(|node| {
                node.role() == Role::ListBoxOption && node.is_selected() == Some(true)
            }),
            || "reopened combobox did not publish the committed option".into(),
        )?;
    }
    Ok(())
}

/// Filters the commands and selects a result, emitting precisely one `matrix.selected("pear")`.
/// Uses the same endpoints as the Combobox contract.
pub fn run_command_palette_contract(session: &mut MatrixSession<'_>) -> Result<(), StepError> {
    filter_to_pear(session)?;
    choose_item(session, "filter.match")?;
    require(presented(session, "filter.panel")?.is_none(), || {
        "command palette stayed open after running a command".into()
    })?;
    require(
        trigger_count(session, "matrix.selected", Some(&"pear".into())) == 1,
        || "command palette did not run the filtered command exactly once".into(),
    )
}

fn filter_to_pear(session: &mut MatrixSession<'_>) -> Result<(), StepError> {
    activate(session, "filter.trigger")?;
    let panel = presented(session, "filter.panel")?
        .ok_or_else(|| StepError::contract("results panel did not open"))?;
    require(
        focused(session, session.modality().seat()) == Some(session.node("filter.editor")?),
        || "query editor did not receive focus".into(),
    )?;
    enter_text(session, "filter.editor", "pea", "pea")?;
    check_filtered(session)?;
    session.interrupt()?;
    if session.perturbation() == Perturbation::WindowBlur
        && presented(session, "filter.panel")?.is_none()
    {
        activate(session, "filter.trigger")?;
        enter_text(session, "filter.editor", "pea", "pea")?;
    }
    require(presented(session, "filter.panel")? == Some(panel), || {
        "results panel lost its retained identity".into()
    })?;
    check_filtered(session)
}

fn check_filtered(session: &MatrixSession<'_>) -> Result<(), StepError> {
    let editor = session.node("filter.editor")?;
    let item = session.node("filter.match")?;
    let tree = &session.tester().tree;
    let hidden = session
        .find("filter.hidden")?
        .is_none_or(|node| !tree.eligibility(node).is_painted());
    require(hidden && tree.eligibility(item).is_painted(), || {
        "filter did not leave just the matching option".into()
    })?;
    if session.accesskit().is_some() {
        require(
            session.accesskit_node(editor).is_some_and(|node| {
                node.role() == Role::EditableComboBox
                    && node.active_descendant().is_some_and(|active| {
                        session
                            .accesskit_node(item)
                            .is_some_and(|item| active.id() == item.id())
                    })
            }),
            || "query editor did not expose the matching active option".into(),
        )?;
    }
    Ok(())
}

/// Drives a popup from the roving `menu.bar`, using the standard Menu endpoints.
pub fn run_menu_bar_contract(session: &mut MatrixSession<'_>) -> Result<(), StepError> {
    if session.accesskit().is_some() {
        let bar = session.node("menu.bar")?;
        require(
            session.accesskit_node(bar).is_some_and(|node| {
                node.role() == Role::MenuBar
                    && node.data().orientation() == Some(Orientation::Horizontal)
            }),
            || "menu bar did not publish its native role and orientation".into(),
        )?;
    }
    super::run_menu_contract(session)
}

/// Opens `menu.panel` via a contextual gesture, then invokes `menu.second` once.
pub fn run_context_menu_contract(session: &mut MatrixSession<'_>) -> Result<(), StepError> {
    let trigger = "menu.trigger";
    let panel = "menu.panel";
    let choice = "menu.second";
    require(presented(session, panel)?.is_none(), || {
        "context menu started open".into()
    })?;
    open_context(session, trigger)?;
    let opened = presented(session, panel)?
        .ok_or_else(|| StepError::contract("context gesture did not open the menu"))?;
    if session.accesskit().is_some() {
        require(
            session
                .accesskit_node(opened)
                .is_some_and(|node| node.role() == Role::Menu),
            || "context panel has no native Menu role".into(),
        )?;
    }
    session.interrupt()?;
    if session.perturbation() == Perturbation::WindowBlur {
        require(presented(session, panel)?.is_none(), || {
            "window blur did not close context menu".into()
        })?;
        open_context(session, trigger)?;
    } else {
        require(presented(session, panel)? == Some(opened), || {
            "context menu lost its layer across the checkpoint".into()
        })?;
    }
    MenuDriver { trigger }.choose(session, choice)?;
    require(presented(session, panel)?.is_none(), || {
        "context menu stayed open after choice".into()
    })?;
    require(
        trigger_count(session, "matrix.selected", Some(&"pear".into())) == 1,
        || "context menu did not invoke the item exactly once".into(),
    )
}

fn open_context(session: &mut MatrixSession<'_>, trigger: &str) -> Result<(), StepError> {
    match session.modality() {
        Modality::Mouse => {
            let pointer = PointerId::Mouse;
            let point =
                session
                    .tester()
                    .gesture_point_for_node(session.node(trigger)?, pointer, true)?;
            for phase in [
                PointerPhase::Down(PointerButton::Secondary),
                PointerPhase::Up(PointerButton::Secondary),
            ] {
                session.dispatch("context click", phase.at(pointer, point))?;
            }
            Ok(())
        }
        Modality::Touch => {
            let pointer = PointerId::Touch(1);
            let point = press(session, trigger, pointer)?;
            release(session, trigger, pointer, point)
        }
        Modality::AccessKit => session.accesskit_action(
            "show context menu",
            session.node(trigger)?,
            Action::ShowContextMenu,
            None,
        ),
        _ => {
            focus(session, trigger)?;
            key(session, KeyCode::ContextMenu)
        }
    }
}

/// Opens the nonmodal `overlay.panel`, then activates `overlay.close` and checks focus return.
pub fn run_popover_contract(session: &mut MatrixSession<'_>) -> Result<(), StepError> {
    let overlay = OverlayDriver {
        trigger: "overlay.trigger",
        panel: "overlay.panel",
        close: "overlay.close",
    };
    let opener = session.node(overlay.trigger)?;
    require(overlay.presented_panel(session)?.is_none(), || {
        "popover started open".into()
    })?;
    overlay.open(session)?;
    let panel = overlay
        .presented_panel(session)?
        .ok_or_else(|| StepError::contract("popover did not open"))?;
    check_panel(session, panel, Role::Dialog)?;
    session.interrupt()?;
    if session.perturbation() == Perturbation::WindowBlur
        && overlay.presented_panel(session)?.is_none()
    {
        overlay.open(session)?;
    }
    require(overlay.presented_panel(session)? == Some(panel), || {
        "popover lost its retained panel".into()
    })?;
    overlay.dismiss(session)?;
    require(overlay.presented_panel(session)?.is_none(), || {
        "popover remained open".into()
    })?;
    require(
        focused(session, session.modality().seat()) == Some(opener),
        || "popover did not restore opener focus".into(),
    )
}

/// Shows the nonmodal hover preview through pointer or focus, then removes the initiating interest.
pub fn run_hover_card_contract(session: &mut MatrixSession<'_>) -> Result<(), StepError> {
    run_hover_contract(session, Role::Dialog)
}

/// Shows a Tooltip through pointer or focus, then removes the initiating interest.
pub fn run_tooltip_contract(session: &mut MatrixSession<'_>) -> Result<(), StepError> {
    run_hover_contract(session, Role::Tooltip)
}

fn run_hover_contract(session: &mut MatrixSession<'_>, role: Role) -> Result<(), StepError> {
    let trigger = "overlay.trigger";
    let panel = "overlay.panel";
    require(presented(session, panel)?.is_none(), || {
        "hover panel started open".into()
    })?;
    if session.modality() == Modality::Mouse {
        let pointer = PointerId::Mouse;
        let point =
            session
                .tester()
                .gesture_point_for_node(session.node(trigger)?, pointer, true)?;
        session.dispatch(
            "hover trigger",
            PointerPhase::Move([0.0; 2]).at(pointer, point),
        )?;
    } else {
        if session.modality() == Modality::AccessKit {
            // Fret opens these previews on focus-visible. Enter keyboard modality before
            // sending the native focus request, as a keyboard-driven screen reader would.
            key(session, KeyCode::Function(2))?;
        }
        focus(session, trigger)?;
        require(
            session
                .tester()
                .tree
                .focus_visible_for_seat(session.modality().seat()),
            || "preview trigger did not receive visible focus".into(),
        )?;
    }
    let opened = presented(session, panel)?
        .ok_or_else(|| StepError::contract("hover or focus did not present the panel"))?;
    check_panel(session, opened, role)?;
    if role == Role::Tooltip && session.accesskit().is_some() {
        require(
            session
                .accesskit_node(session.node(trigger)?)
                .is_some_and(|trigger| {
                    session.accesskit_node(opened).is_some_and(|panel| {
                        trigger.data().described_by().contains(&panel.locate().0)
                    })
                }),
            || "shown Tooltip is missing from its trigger's description".into(),
        )?;
    }
    session.interrupt()?;
    if session.perturbation() == Perturbation::MidGestureHotReload {
        require(presented(session, panel)? == Some(opened), || {
            "reload dropped the open preview".into()
        })?;
    }
    if session.modality() == Modality::Mouse {
        session.dispatch(
            "leave tooltip region",
            InputEvent::PointerLeave {
                id: PointerId::Mouse,
            },
        )?;
    } else {
        focus(session, "overlay.other")?;
    }
    require(presented(session, panel)?.is_none(), || {
        "panel stayed open after trigger lost hover/focus".into()
    })?;
    require(session.accesskit_node(opened).is_none(), || {
        "closed preview is still in the native tree".into()
    })
}

fn presented(session: &MatrixSession<'_>, endpoint: &str) -> Result<Option<NodeId>, StepError> {
    Ok(session
        .find(endpoint)?
        .filter(|&node| session.tester().tree.layers().contains(node)))
}

fn check_panel(session: &MatrixSession<'_>, panel: NodeId, role: Role) -> Result<(), StepError> {
    if session.accesskit().is_some() {
        require(
            session
                .accesskit_node(panel)
                .is_some_and(|node| node.role() == role && !node.is_modal()),
            || format!("popup did not expose a nonmodal {role:?}"),
        )?;
    }
    Ok(())
}

/// Enqueues a persistent toast, verifies its native live region and dismisses its assigned card.
/// Maps `toast.root`, `toast.item`, and `toast.dismiss` to the first slot.
pub fn run_toast_viewport_contract(session: &mut MatrixSession<'_>) -> Result<(), StepError> {
    let root = session.node("toast.root")?;
    let deck = session
        .tester()
        .base
        .control(root)
        .ok_or_else(|| StepError::contract("missing toast viewport"))?;
    let id = session.step_and_audit("enqueue persistent toast", |ui| {
        ui.base
            .push_toast(&mut ui.tree, deck, Toast::new("Draft saved", None))
            .ok_or_else(|| StepError::contract("persistent toast was not accepted"))
    })?;
    let check = |session: &MatrixSession<'_>| -> Result<(), StepError> {
        let item = session.node("toast.item")?;
        require(
            session
                .tester()
                .base
                .toast_presentations(deck)
                .any(|entry| entry.id == id && entry.node == Some(item) && entry.interactive),
            || "persistent toast lost its interactive card".into(),
        )?;
        if session.accesskit().is_some() {
            require(
                session
                    .accesskit_node(item)
                    .is_some_and(|node| node.role() == Role::Status && node.live() == Live::Polite),
                || "toast card did not expose a polite Status".into(),
            )?;
        }
        Ok(())
    };
    check(session)?;
    session.interrupt()?;
    check(session)?;
    let item = session.node("toast.item")?;
    activate(session, "toast.dismiss")?;
    require(
        session
            .tester()
            .base
            .toast_presentations(deck)
            .next()
            .is_none(),
        || "dismissed toast remained queued".into(),
    )?;
    require(session.accesskit_node(item).is_none(), || {
        "dismissed toast remained in the native tree".into()
    })
}
